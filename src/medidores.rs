// SPDX-License-Identifier: GPL-2.0-only
// Según phydm, del driver rtl8188eus de Realtek (github.com/aircrack-ng/rtl8188eus):
//   Copyright (c) 2007 - 2017 Realtek Corporation.
//! Los medidores escondidos del chip: piso de ruido, ocupación del canal y espectro. Ninguno
//! transmite: miden lo que entra por la antena. Salen del código de Realtek para sus drivers
//! (`phydm_noisemonitor.c`, `phydm_ccx.c` y `phydm_psd.c` del driver rtl8188eus), que el kernel
//! no usa. Con la antena, la ocupación mide lo que dice, el ruido sirve para comparar canales, y el
//! detalle del espectro no se pudo validar (docs/NOTAS.md §14).
//!
//! - **Piso de ruido**: el chip mide todo el tiempo la potencia que entra cuando no llega ninguna
//!   trama ("potencia en reposo", `0x8f8`). Se congela el reporte, se lee, y se suelta.
//!   Ruido en dBm = -110 + ganancia inicial (IGI) + reporte / 2.
//! - **Ocupación del canal** (CLM, "channel load measurement"): durante un período, el chip cuenta
//!   cuánto tiempo el canal estuvo ocupado (la señal de "canal ocupado", CCA, prendida).
//! - **Espectro** (PSD, "power spectral density"): el chip hace una FFT de 128 puntos de lo que
//!   entra y da la potencia de un punto por vez. Para que no se ponga a recibir tramas en el
//!   medio, se le "tapan los oídos": ganancia muy baja, sin bloque CCK, y la matriz de corrección
//!   IQ en cero (así el OFDM no detecta nada). Y se corta el bus de 3 hilos que maneja la radio.
//!   Al terminar, todo vuelve a como estaba.

use crate::chip::Antena;
use crate::registros::*;
use std::collections::VecDeque;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Puntos de la FFT del espectro.
pub const PUNTOS: usize = 128;

pub struct Ruido {
    /// Los reportes crudos (byte con signo, en medios dB).
    pub crudos: Vec<i8>,
    pub igi: u8,
    /// -110 + IGI + promedio / 2.
    pub dbm: f64,
}

/// El piso de ruido con la ganancia inicial `igi` (Realtek usa 0x32 para medirlo).
pub fn piso_de_ruido(a: &Antena, igi: u8, muestras: usize) -> io::Result<Ruido> {
    let original = a.leer32(OFDM0_AGC_CORE1)?;
    a.escribir32(OFDM0_AGC_CORE1, (original & !IGI_MASCARA) | igi as u32)?;
    sleep(Duration::from_millis(10));
    let ganancia = a.leer32(FPGA0_TX_GAIN_STAGE)?;
    let mut crudos = Vec::with_capacity(muestras);
    let r = (|| -> io::Result<()> {
        for _ in 0..muestras {
            a.escribir32(FPGA0_TX_GAIN_STAGE, ganancia | CONGELAR_REPOSO)?;
            crudos.push(a.leer32(POTENCIA_EN_REPOSO)? as u8 as i8);
            a.escribir32(FPGA0_TX_GAIN_STAGE, ganancia & !CONGELAR_REPOSO)?;
        }
        Ok(())
    })();
    a.escribir32(FPGA0_TX_GAIN_STAGE, ganancia)?;
    a.escribir32(OFDM0_AGC_CORE1, original)?;
    r?;
    let promedio = crudos.iter().map(|&x| x as f64 / 2.0).sum::<f64>() / crudos.len().max(1) as f64;
    Ok(Ruido {
        crudos,
        igi,
        dbm: -110.0 + igi as f64 + promedio,
    })
}

pub struct Ocupacion {
    /// El chip avisó que terminó (bit 16 de 0x8b4).
    pub listo: bool,
    pub periodo_4us: u16,
    pub ocupado_4us: u16,
}

impl Ocupacion {
    pub fn porcentaje(&self) -> f64 {
        self.ocupado_4us as f64 * 100.0 / self.periodo_4us.max(1) as f64
    }
}

/// Mide qué parte del tiempo está ocupado el canal durante `periodo_4us` × 4 µs (máximo 262 ms).
pub fn ocupacion(a: &Antena, periodo_4us: u16) -> io::Result<Ocupacion> {
    a.cambiar32(CLM_PERIODO, 0xffff, periodo_4us as u32)?;
    // Reiniciar el bloque con todo apagado (como phydm_ccx_hw_restart) y disparar (0 → 1).
    let control = a.leer32(CCX_CONTROL)? & !(0x7 | CCX_REINICIAR);
    a.escribir32(CCX_CONTROL, control)?;
    a.escribir32(CCX_CONTROL, control | CCX_REINICIAR)?;
    let inicio = Instant::now();
    a.escribir32(CCX_CONTROL, control | CCX_REINICIAR | CCX_DISPARAR_CLM)?;
    let dura = Duration::from_micros(periodo_4us as u64 * 4);
    sleep(dura);
    let mut listo = false;
    while inicio.elapsed() < dura * 2 + Duration::from_millis(100) {
        if a.leer32(PSD_REPORTE)? & CLM_LISTO != 0 {
            listo = true;
            break;
        }
        sleep(Duration::from_millis(5));
    }
    let ocupado_4us = (a.leer32(CLM_RESULTADO)? & 0xffff) as u16;
    a.escribir32(CCX_CONTROL, control | CCX_REINICIAR)?;
    Ok(Ocupacion {
        listo,
        periodo_4us,
        ocupado_4us,
    })
}

/// Cuántas mediciones se promedian para mostrar "ahora" (el panel).
const RECIENTES: usize = 20;

/// La ocupación medida de a poco mientras se escucha (`interfaz` y `panel`): una medición por cada
/// estadía en un canal. El chip mide solo; acá sólo se dispara al llegar al canal y se lee antes de
/// irse, así que la recepción no se frena (son 4 control transfers por salto).
pub struct OcupacionContinua {
    /// Lo que dura cada medición, en pasos de 4 µs: un poco menos que la estadía en el canal, para
    /// que termine antes del salto.
    periodo_4us: u16,
    /// El valor de `CCX_CONTROL` con el bloque reiniciado y el disparo en 0.
    control: u32,
    /// La medición en curso: en qué canal y cuándo se disparó.
    en_curso: Option<(u8, Instant)>,
    /// Por canal (índice = número de canal): tiempo ocupado y tiempo medido, en pasos de 4 µs.
    /// `total` es desde que arrancó; `ventana`, desde la última vez que se la pidió.
    total: [(u64, u64); 15],
    ventana: [(u64, u64); 15],
    recientes: [VecDeque<f64>; 15],
    pub ventana_desde: Instant,
    /// Mediciones que no estaban listas al saltar (se descartan).
    pub perdidas: u64,
}

impl OcupacionContinua {
    /// Prepara el bloque de medición. `estadia` es cuánto se queda en cada canal.
    pub fn nueva(a: &Antena, estadia: Duration) -> io::Result<OcupacionContinua> {
        let ms = (estadia.as_millis() as u64)
            .saturating_sub(15)
            .clamp(20, 262);
        let periodo_4us = (ms * 250) as u16; // 1 ms = 250 pasos de 4 µs
        a.cambiar32(CLM_PERIODO, 0xffff, periodo_4us as u32)?;
        // Reiniciar el bloque una vez, como phydm_ccx_hw_restart.
        let control = a.leer32(CCX_CONTROL)? & !(0x7 | CCX_REINICIAR);
        a.escribir32(CCX_CONTROL, control)?;
        a.escribir32(CCX_CONTROL, control | CCX_REINICIAR)?;
        Ok(OcupacionContinua {
            periodo_4us,
            control: control | CCX_REINICIAR,
            ..OcupacionContinua::vacia()
        })
    }

    /// Sin ninguna medición todavía (y, sin antena, para anotarle valores inventados).
    pub fn vacia() -> OcupacionContinua {
        OcupacionContinua {
            periodo_4us: 0,
            control: 0,
            en_curso: None,
            total: [(0, 0); 15],
            ventana: [(0, 0); 15],
            recientes: Default::default(),
            ventana_desde: Instant::now(),
            perdidas: 0,
        }
    }

    /// Hay una medición en curso.
    pub fn midiendo(&self) -> bool {
        self.en_curso.is_some()
    }

    /// Si cambia la estadía en cada canal (orden "ms"), cambia lo que dura cada medición.
    pub fn ajustar(&mut self, a: &Antena, estadia: Duration) -> io::Result<()> {
        let ms = (estadia.as_millis() as u64)
            .saturating_sub(15)
            .clamp(20, 262);
        self.periodo_4us = (ms * 250) as u16;
        self.en_curso = None;
        a.cambiar32(CLM_PERIODO, 0xffff, self.periodo_4us as u32)
    }

    /// Dispara una medición en `canal` (recién llegado a ese canal).
    pub fn empezar(&mut self, a: &Antena, canal: u8) -> io::Result<()> {
        a.escribir32(CCX_CONTROL, self.control)?;
        a.escribir32(CCX_CONTROL, self.control | CCX_DISPARAR_CLM)?;
        self.en_curso = Some((canal, Instant::now()));
        Ok(())
    }

    /// Si la medición en curso ya terminó, la anota en su canal y devuelve true.
    pub fn cosechar(&mut self, a: &Antena) -> io::Result<bool> {
        let Some((canal, inicio)) = self.en_curso else {
            return Ok(false);
        };
        if inicio.elapsed() < Duration::from_micros(self.periodo_4us as u64 * 4)
            || a.leer32(PSD_REPORTE)? & CLM_LISTO == 0
        {
            return Ok(false);
        }
        let ocupado = (a.leer32(CLM_RESULTADO)? & 0xffff).min(self.periodo_4us as u32);
        self.anotar(canal, ocupado as u64, self.periodo_4us as u64);
        self.en_curso = None;
        Ok(true)
    }

    pub fn anotar(&mut self, canal: u8, ocupado: u64, medido: u64) {
        let c = (canal as usize).min(14);
        if self.recientes[c].len() >= RECIENTES {
            self.recientes[c].pop_front();
        }
        self.recientes[c].push_back(ocupado as f64 * 100.0 / medido.max(1) as f64);
        for t in [&mut self.total[c], &mut self.ventana[c]] {
            t.0 += ocupado;
            t.1 += medido;
        }
    }

    /// Antes de saltar: si la medición no terminó, no sirve (mediría dos canales).
    pub fn abandonar(&mut self) {
        if self.en_curso.take().is_some() {
            self.perdidas += 1;
        }
    }

    /// Porcentaje ocupado por canal, de los canales con alguna medición.
    fn porcentajes(t: &[(u64, u64); 15]) -> Vec<(u8, f64)> {
        (1..15)
            .filter(|&c| t[c].1 > 0)
            .map(|c| (c as u8, t[c].0 as f64 * 100.0 / t[c].1 as f64))
            .collect()
    }

    /// Por canal, el promedio de las últimas mediciones.
    pub fn recientes(&self) -> Vec<(u8, f64)> {
        (1..15)
            .filter(|&c| !self.recientes[c].is_empty())
            .map(|c| {
                let v = &self.recientes[c];
                (c as u8, v.iter().sum::<f64>() / v.len() as f64)
            })
            .collect()
    }

    /// Para el resumen: "1:45% 6:30% 11:60%" desde que arrancó.
    pub fn texto_total(&self) -> String {
        let v: Vec<String> = Self::porcentajes(&self.total)
            .iter()
            .map(|(c, p)| format!("{c}:{p:.0}%"))
            .collect();
        v.join(" ")
    }

    /// Para la orden `ocupacion`: "1=45.2 2=30.1 ... en 61 s", desde la última vez; y empieza de nuevo.
    pub fn tomar_ventana(&mut self) -> String {
        let v: Vec<String> = Self::porcentajes(&self.ventana)
            .iter()
            .map(|(c, p)| format!("{c}={p:.1}"))
            .collect();
        let s = format!(
            "{} en {} s",
            v.join(" "),
            self.ventana_desde.elapsed().as_secs()
        );
        self.ventana = [(0, 0); 15];
        self.ventana_desde = Instant::now();
        s
    }
}

/// La ocupación con una ganancia inicial (IGI) dada, devolviendo la de antes al terminar.
pub fn ocupacion_con_igi(a: &Antena, igi: u8, periodo_4us: u16) -> io::Result<Ocupacion> {
    let original = a.leer32(OFDM0_AGC_CORE1)?;
    a.escribir32(OFDM0_AGC_CORE1, (original & !IGI_MASCARA) | igi as u32)?;
    sleep(Duration::from_millis(5));
    let r = ocupacion(a, periodo_4us);
    a.escribir32(OFDM0_AGC_CORE1, original)?;
    r
}

/// Los dos puntos del centro de la FFT (en el orden de `espectro`): traen siempre lo mismo.
pub fn es_centro(i: usize) -> bool {
    i == PUNTOS / 2 || i == PUNTOS / 2 + 1
}

/// El espectro: los 128 puntos de la FFT, de la frecuencia más baja a la más alta, como el
/// reporte crudo promediado en `pasadas` vueltas. `igi` es la ganancia (Realtek usa 0x3c).
/// Si `ancho_40` es true, además se abre el filtro de la radio a 40 MHz mientras se mide.
pub fn espectro(a: &Antena, igi: u8, pasadas: usize, ancho_40: bool) -> io::Result<Vec<f64>> {
    let igi0 = a.leer32(OFDM0_AGC_CORE1)?;
    let modo0 = a.leer32(FPGA0_RF_MODE)?;
    let iq_a0 = a.leer32(OFDM0_RX_IQ_A)?;
    let iq_b0 = a.leer32(OFDM0_RX_IQ_B)?;
    let analog0 = a.leer32(FPGA0_ANALOG4)?;
    let psd0 = a.leer32(PSD_FUNCION)?;
    let rf0 = a.rf_leer(RF_CANAL)?;
    let r = (|| -> io::Result<Vec<f64>> {
        // 1. Taparle los oídos: ganancia mínima, sin CCK, sin OFDM.
        a.escribir32(OFDM0_AGC_CORE1, (igi0 & !IGI_MASCARA) | 0x6e)?;
        a.escribir32(FPGA0_RF_MODE, modo0 & !RF_MODE_CCK)?;
        a.escribir32(OFDM0_RX_IQ_A, 0)?;
        a.escribir32(OFDM0_RX_IQ_B, 0)?;
        // 2. La ganancia con la que se mide, y el ancho del filtro de la radio.
        a.escribir32(OFDM0_AGC_CORE1, (igi0 & !IGI_MASCARA) | igi as u32)?;
        if ancho_40 {
            // En el 8188E: bits 11:10 = 01 es 40 MHz (11 es 20 MHz), como en rtl8xxxu.
            a.rf_escribir(RF_CANAL, (rf0 & !RF_ANCHO_MASCARA) | 0x0400)?;
        }
        // 3. Cortar el bus de 3 hilos con la radio.
        a.escribir32(FPGA0_ANALOG4, analog0 | TRES_HILOS_CORTADO)?;
        sleep(Duration::from_millis(1));
        // 4. Punto por punto: el índice en los bits 9:0, y un pulso en el bit 22.
        let base = psd0 & !(PSD_TONO | PSD_DISPARAR);
        let mut suma = vec![0f64; PUNTOS];
        for _ in 0..pasadas {
            for (i, s) in suma.iter_mut().enumerate() {
                // El punto 0 de la FFT es el centro: se recorre de -64 a +63.
                let tono = ((i + PUNTOS / 2) % PUNTOS) as u32;
                a.escribir32(PSD_FUNCION, base | tono)?;
                a.escribir32(PSD_FUNCION, base | tono | PSD_DISPARAR)?;
                a.escribir32(PSD_FUNCION, base | tono)?;
                *s += (a.leer32(PSD_REPORTE)? & 0xffff) as f64;
            }
        }
        Ok(suma.iter().map(|s| s / pasadas.max(1) as f64).collect())
    })();
    // Volver todo a como estaba, pase lo que pase.
    let vuelta = (|| -> io::Result<()> {
        a.escribir32(FPGA0_ANALOG4, analog0)?;
        a.escribir32(PSD_FUNCION, psd0)?;
        if ancho_40 {
            a.rf_escribir(RF_CANAL, rf0)?;
        }
        a.escribir32(OFDM0_RX_IQ_A, iq_a0)?;
        a.escribir32(OFDM0_RX_IQ_B, iq_b0)?;
        a.escribir32(FPGA0_RF_MODE, modo0)?;
        a.escribir32(OFDM0_AGC_CORE1, igi0)
    })();
    let v = r?;
    vuelta?;
    Ok(v)
}

/// Del reporte crudo a dB: 10·log10(reporte) + IGI (como `odm_convert_to_db` + igi de Realtek),
/// y -110 para llevarlo a algo parecido a dBm (la misma escala que el IGI).
pub fn a_dbm(crudo: f64, igi: u8) -> f64 {
    10.0 * crudo.max(1.0).log10() + igi as f64 - 110.0
}

/// Una línea con un carácter por punto, de más bajo a más alto, entre `min` y `max`.
pub fn dibujo(valores: &[f64], min: f64, max: f64) -> String {
    const NIVELES: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    valores
        .iter()
        .map(|&v| {
            let x = ((v - min) / (max - min).max(0.001) * 8.0).round();
            NIVELES[x.clamp(0.0, 8.0) as usize]
        })
        .collect()
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn de_crudo_a_dbm() {
        assert_eq!(a_dbm(1.0, 0x3c), -50.0);
        assert_eq!(a_dbm(100.0, 0x3c), -30.0);
        assert_eq!(a_dbm(0.0, 0x3c), -50.0, "el 0 no da menos infinito");
    }

    #[test]
    fn el_dibujo() {
        assert_eq!(dibujo(&[0.0, 4.0, 8.0], 0.0, 8.0), " ▄█");
        assert_eq!(dibujo(&[5.0, 5.0], 5.0, 5.0), "  ", "sin rango no explota");
    }

    #[test]
    fn ocupacion_por_canal() {
        let mut o = OcupacionContinua::vacia();
        o.anotar(11, 30_000, 50_000);
        o.anotar(11, 20_000, 50_000);
        o.anotar(6, 5_000, 50_000);
        assert_eq!(o.texto_total(), "6:10% 11:50%");
        let v = o.tomar_ventana();
        assert!(v.starts_with("6=10.0 11=50.0 en "), "{v}");
        assert!(
            o.tomar_ventana().starts_with(" en "),
            "la ventana empieza de cero"
        );
        assert_eq!(o.texto_total(), "6:10% 11:50%", "el total sigue");
        assert_eq!(o.recientes(), [(6, 10.0), (11, 50.0)]);
        for _ in 0..RECIENTES {
            o.anotar(6, 45_000, 50_000);
        }
        assert_eq!(o.recientes()[0], (6, 90.0), "sólo las últimas");
        o.en_curso = Some((1, Instant::now()));
        o.abandonar();
        o.abandonar();
        assert_eq!(o.perdidas, 1);
    }

    #[test]
    fn porcentaje_de_ocupacion() {
        let o = Ocupacion {
            listo: true,
            periodo_4us: 25_000,
            ocupado_4us: 5_000,
        };
        assert_eq!(o.porcentaje(), 20.0);
    }
}
