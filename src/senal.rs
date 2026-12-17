// SPDX-License-Identifier: GPL-2.0-only
//! ¿Por qué rtl8xxxu anota a -65/-95 dBm entre 1 y 25% de las tramas de un router que
//! está al lado (-15/-31 dBm)? docs/NOTAS.md §9 tiene el razonamiento; esto junta los datos para
//! confirmarlo con la antena: por cada transmisor, la señal de cada trama, el reporte crudo del
//! AGC (LNA y VGA), y cuánto tiempo pasó desde que terminó la trama anterior en el aire.

use crate::ieee80211::{mac_texto, Mac, Trama};
use crate::rx::{senal, senal_cck_realtek, Descriptor, EstadoPhy};
use std::collections::HashMap;

/// Cuánto ocupa una trama en el aire, en µs, según velocidad y largo (con el FCS). Es una
/// estimación: alcanza para saber si dos tramas vinieron pegadas.
pub fn duracion_us(d: &Descriptor, largo: usize) -> u32 {
    let bits = 8 * largo as u32;
    if d.es_cck() {
        let preambulo = if d.preambulo_corto { 96 } else { 192 };
        // 1, 2, 5.5 y 11 Mbit/s, en décimas para no usar decimales.
        let decimas = [10, 20, 55, 110][d.tasa as usize & 3];
        preambulo + (bits * 10).div_ceil(decimas)
    } else {
        // OFDM: símbolos de 4 µs; cada uno lleva "bits por símbolo" según la velocidad.
        // Se agregan 16 bits de servicio y 6 de cola.
        let (preambulo, por_simbolo) = if d.ht {
            const HT: [u32; 8] = [26, 52, 78, 104, 156, 208, 234, 260];
            (36, HT[(d.tasa.saturating_sub(12) & 7) as usize])
        } else {
            const OFDM: [u32; 8] = [24, 36, 48, 72, 96, 144, 192, 216];
            (20, OFDM[(d.tasa.saturating_sub(4) & 7) as usize])
        };
        preambulo + 4 * (16 + bits + 6).div_ceil(por_simbolo)
    }
}

pub struct Muestra {
    pub tsf: u32,
    pub nombre: &'static str,
    pub ssid: Option<String>,
    pub tasa: String,
    pub cck: bool,
    pub dbm: i32,
    pub dbm_realtek: Option<i32>,
    pub agc: u8,
    /// En CCK, el byte 4 del estado del PHY: la calidad de la señal que midió el chip (cuánto se
    /// parece lo recibido al código de Barker). Si la ganancia hubiera estado mal de verdad, la
    /// señal se recortaría y la calidad empeoraría.
    pub calidad: u8,
    /// Número de secuencia y reloj del AP (en beacons): sirven para probar que una trama
    /// "débil" viene del mismo equipo que las fuertes (un solo contador, un solo reloj).
    pub secuencia: Option<u16>,
    pub reloj_ap: Option<u64>,
    /// µs entre el fin de la trama anterior (de cualquiera) y el principio de esta.
    pub hueco_us: Option<i64>,
    pub anterior: Option<Mac>,
    pub agc_anterior: Option<u8>,
}

#[derive(Default)]
pub struct Diagnostico {
    por_origen: HashMap<Mac, Vec<Muestra>>,
    ultimo_fin: Option<u32>,
    ultimo_origen: Option<Mac>,
    ultimo_agc: Option<u8>,
}

fn mediana(v: &mut [i64]) -> Option<i64> {
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    Some(v[v.len() / 2])
}

/// Los pares (LNA, VGA) más comunes, en texto.
fn pares_agc(m: &[&Muestra]) -> String {
    let mut c: HashMap<(u8, u8), usize> = HashMap::new();
    for x in m.iter().filter(|x| x.cck) {
        *c.entry((x.agc >> 5, x.agc & 0x1f)).or_default() += 1;
    }
    let mut v: Vec<_> = c.into_iter().collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.1));
    if v.is_empty() {
        return "(ninguna CCK)".into();
    }
    v.iter()
        .take(4)
        .map(|((l, g), n)| format!("LNA {l} VGA {g}: {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Diagnostico {
    /// Anota una trama sana (CRC bien) que trajo estado del PHY. `largo` incluye el FCS.
    pub fn agregar(&mut self, d: &Descriptor, phy: &EstadoPhy, t: &Trama, largo: usize) {
        let hueco_us = self
            .ultimo_fin
            .map(|fin| d.tsf.wrapping_sub(fin) as i32 as i64);
        let fin = d.tsf.wrapping_add(duracion_us(d, largo));
        let anterior = self.ultimo_origen;
        let agc_anterior = self.ultimo_agc;
        self.ultimo_fin = Some(fin);
        self.ultimo_origen = t.origen;
        self.ultimo_agc = Some(phy.agc_cck);
        let Some(origen) = t.origen else {
            return; // ACK y CTS no dicen quién los mandó
        };
        self.por_origen.entry(origen).or_default().push(Muestra {
            tsf: d.tsf,
            nombre: t.nombre(),
            ssid: if t.es_beacon_o_respuesta() {
                t.ssid()
            } else {
                None
            },
            tasa: d.tasa_texto(),
            cck: d.es_cck(),
            dbm: senal(d, phy),
            dbm_realtek: d.es_cck().then(|| senal_cck_realtek(phy)),
            agc: phy.agc_cck,
            calidad: phy.potencia_o_calidad,
            secuencia: t.secuencia,
            reloj_ap: t.reloj_del_ap(),
            hueco_us,
            anterior,
            agc_anterior,
        });
    }

    /// El informe: para cada transmisor con suficientes tramas, comparar las "caídas" (20 dB o
    /// más por debajo de su mediana) con las normales.
    pub fn informe(&self, minimo: usize) -> String {
        let mut s = String::new();
        let mut origenes: Vec<_> = self
            .por_origen
            .iter()
            .filter(|(_, v)| v.len() >= minimo)
            .collect();
        origenes.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
        if origenes.is_empty() {
            return format!("ningún transmisor llegó a {minimo} tramas sanas\n");
        }
        for (origen, muestras) in origenes {
            let mut dbm: Vec<i64> = muestras.iter().map(|m| m.dbm as i64).collect();
            let med = mediana(&mut dbm).unwrap_or(0);
            let (caidas, normales): (Vec<&Muestra>, Vec<&Muestra>) =
                muestras.iter().partition(|m| (m.dbm as i64) < med - 20);
            let ssid = muestras
                .iter()
                .find_map(|m| m.ssid.clone())
                .unwrap_or_default();
            s += &format!(
                "\n{} \"{}\": {} tramas, mediana {} dBm, {} caídas ({:.1}%)\n",
                mac_texto(origen),
                ssid,
                muestras.len(),
                med,
                caidas.len(),
                100.0 * caidas.len() as f64 / muestras.len() as f64
            );
            s += &format!("  AGC normales: {}\n", pares_agc(&normales));
            if caidas.is_empty() {
                continue;
            }
            s += &format!("  AGC caídas:   {}\n", pares_agc(&caidas));
            let cck = caidas.iter().filter(|m| m.cck).count();
            s += &format!("  caídas CCK: {cck} de {}\n", caidas.len());
            let resumen_hueco = |m: &[&Muestra]| {
                let mut h: Vec<i64> = m.iter().filter_map(|x| x.hueco_us).collect();
                let pegadas = h.iter().filter(|&&x| (0..60).contains(&x)).count();
                let total = h.len().max(1);
                format!(
                    "mediana {} µs, pegadas a la anterior (<60 µs) {:.0}%",
                    mediana(&mut h).map(|x| x.to_string()).unwrap_or("-".into()),
                    100.0 * pegadas as f64 / total as f64
                )
            };
            s += &format!(
                "  hueco desde la trama anterior: caídas {}; normales {}\n",
                resumen_hueco(&caidas),
                resumen_hueco(&normales)
            );
            let calidad = |m: &[&Muestra]| {
                let mut v: Vec<i64> = m
                    .iter()
                    .filter(|x| x.cck)
                    .map(|x| x.calidad as i64)
                    .collect();
                mediana(&mut v).map(|x| x.to_string()).unwrap_or("-".into())
            };
            s += &format!(
                "  calidad CCK (byte 4 del PHY): caídas mediana {}, normales mediana {}\n",
                calidad(&caidas),
                calidad(&normales)
            );
            let marcadas = |m: &[&Muestra]| {
                m.iter()
                    .filter(|x| x.cck && x.calidad > crate::rx::CALIDAD_CCK_DUDOSA)
                    .count()
            };
            s += &format!(
                "  filtro de calidad (> {}): marca {} de {} caídas y {} de {} normales\n",
                crate::rx::CALIDAD_CCK_DUDOSA,
                marcadas(&caidas),
                caidas.len(),
                marcadas(&normales),
                normales.len()
            );
            let mismo_agc = caidas
                .iter()
                .filter(|m| m.agc_anterior == Some(m.agc))
                .count();
            s += &format!(
                "  caídas con el MISMO reporte de AGC que la trama anterior: {mismo_agc} de {}\n",
                caidas.len()
            );
            s += "  primeras caídas (tsf µs, tipo, red, tasa, dBm kernel/Realtek, LNA/VGA, hueco, anterior, sec, reloj del AP):\n";
            for m in caidas.iter().take(8) {
                s += &format!(
                    "    {:>10} {:<18} {:<22} {:<5} {:>4}/{:<4} {}/{:<2} {:>6} µs  {}  sec {}  {}\n",
                    m.tsf,
                    m.nombre,
                    format!("\"{}\"", m.ssid.clone().unwrap_or_default()),
                    m.tasa,
                    m.dbm,
                    m.dbm_realtek.map(|x| x.to_string()).unwrap_or("-".into()),
                    m.agc >> 5,
                    m.agc & 0x1f,
                    m.hueco_us.map(|x| x.to_string()).unwrap_or("-".into()),
                    m.anterior.map(|a| mac_texto(&a)).unwrap_or("-".into()),
                    m.secuencia.map(|x| x.to_string()).unwrap_or("-".into()),
                    m.reloj_ap.map(|x| format!("{x} µs")).unwrap_or_default(),
                );
            }
        }
        s
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::rx::descriptor;

    #[test]
    fn duraciones() {
        let d = |tasa, ht| Descriptor::desarmar(&descriptor(100, 4, tasa, ht, false, 0)).unwrap();
        // 1 Mbit/s, preámbulo largo: 192 + 8 µs por byte.
        assert_eq!(duracion_us(&d(0, false), 100), 192 + 800);
        // 6 Mbit/s: 20 + 4 × ceil((16 + 800 + 6) / 24) = 20 + 4 × 35.
        assert_eq!(duracion_us(&d(4, false), 100), 160);
        // MCS7: 36 + 4 × ceil(822 / 260) = 36 + 16.
        assert_eq!(duracion_us(&d(19, true), 100), 52);
    }
}
