// SPDX-License-Identifier: GPL-2.0-only
// Derivado del driver rtl8xxxu de Linux:
//   Copyright (c) 2014 - 2017 Jes Sorensen <Jes.Sorensen@gmail.com>
//   Partes: Copyright (c) 2007 - 2011 Realtek Corporation. All rights reserved.
// La otra cuenta de la señal CCK, de drivers/staging/r8188eu de Linux:
//   Copyright (c) 2007 - 2011 Realtek Corporation.
//! Lo que llega por el bulk IN: cada transferencia trae una trama 802.11 precedida por un
//! "descriptor de recepción" de 24 bytes que escribe el chip, y en el medio 32 bytes de "estado
//! del PHY" (cómo sonó la señal). docs/NOTAS.md §6 tiene el dibujo.
//!
//!   [descriptor 24 B][estado del PHY 32 B][relleno 0-3 B][trama 802.11 ... FCS 4 B]
//!
//! Esto no toca el hardware: son funciones puras con pruebas que corren en cualquier compu.

pub const LARGO_DESCRIPTOR: usize = 24;

/// El descriptor de recepción, ya desarmado (`struct rtl8xxxu_rxdesc16` del kernel).
/// Son 6 palabras de 32 bits en little endian; los campos son pedazos de bits de cada palabra.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Descriptor {
    /// Palabra 0, bits 13:0: largo de la trama 802.11 (con el FCS, porque pedimos RCR_APP_FCS).
    pub largo: usize,
    /// Palabra 0, bit 14: el chip calculó el CRC y no coincide con el FCS: la trama llegó dañada.
    pub crc_malo: bool,
    /// Palabra 0, bit 15: error de descifrado (no desciframos nada: no debería aparecer).
    pub icv_malo: bool,
    /// Palabra 0, bits 19:16 × 8: cuántos bytes de estado del PHY vienen después del descriptor.
    pub largo_phy: usize,
    /// Palabra 0, bits 22:20: tipo de cifrado que detectó (0 = ninguno).
    pub cifrado: u8,
    /// Palabra 0, bits 25:24: bytes de relleno entre el estado del PHY y la trama.
    pub relleno: usize,
    /// Palabra 0, bit 26: viene el estado del PHY.
    pub con_phy: bool,
    /// Palabra 2, bits 23:16: cuántas tramas trae la transferencia (si se juntan; acá no).
    pub cantidad: u8,
    /// Palabra 3, bits 5:0: la velocidad (0-3 CCK, 4-11 OFDM, 12+ HT MCS0...).
    pub tasa: u8,
    /// Palabra 3, bit 6: es una trama HT (802.11n).
    pub ht: bool,
    /// Palabra 3, bit 8: preámbulo corto (CCK).
    pub preambulo_corto: bool,
    /// Palabra 3, bit 9: llegó en 40 MHz.
    pub ancho_40: bool,
    /// Palabra 3, bits 15:14: 0 = trama del aire; 1-3 = reporte del firmware (no es una trama).
    pub reporte: u8,
    /// Palabra 5: el reloj del chip (µs) cuando empezó a llegar la trama.
    pub tsf: u32,
}

impl Descriptor {
    pub fn desarmar(b: &[u8]) -> Option<Descriptor> {
        if b.len() < LARGO_DESCRIPTOR {
            return None;
        }
        let p = |i: usize| u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
        let (p0, p2, p3) = (p(0), p(2), p(3));
        let bit = |palabra: u32, n: u32| palabra & (1 << n) != 0;
        Some(Descriptor {
            largo: (p0 & 0x3fff) as usize,
            crc_malo: bit(p0, 14),
            icv_malo: bit(p0, 15),
            largo_phy: ((p0 >> 16) & 0xf) as usize * 8,
            cifrado: ((p0 >> 20) & 0x7) as u8,
            relleno: ((p0 >> 24) & 0x3) as usize,
            con_phy: bit(p0, 26),
            cantidad: ((p2 >> 16) & 0xff) as u8,
            tasa: (p3 & 0x3f) as u8,
            ht: bit(p3, 6),
            preambulo_corto: bit(p3, 8),
            ancho_40: bit(p3, 9),
            reporte: ((p3 >> 14) & 0x3) as u8,
            tsf: p(5),
        })
    }

    /// Bytes que ocupa todo: descriptor + estado del PHY + relleno + trama.
    pub fn largo_total(&self) -> usize {
        LARGO_DESCRIPTOR + self.largo_phy + self.relleno + self.largo
    }

    pub fn es_cck(&self) -> bool {
        !self.ht && self.tasa < 4
    }

    /// El descriptor dice "HT" pero la tasa es de las viejas (0-11): no tiene sentido. Es lo que
    /// hace saltar un WARNING de mac80211 ("rate_idx is not an MCS index: 253").
    pub fn tasa_imposible(&self) -> bool {
        (self.ht && self.tasa < 12) || (!self.ht && self.tasa > 11)
    }

    /// La velocidad en texto ("1M", "54M", "MCS7").
    pub fn tasa_texto(&self) -> String {
        const VIEJAS: [&str; 12] = [
            "1M", "2M", "5.5M", "11M", "6M", "9M", "12M", "18M", "24M", "36M", "48M", "54M",
        ];
        match (self.ht, self.tasa) {
            (false, t) if t < 12 => VIEJAS[t as usize].to_string(),
            (true, t) if t >= 12 => format!("MCS{}", t - 12),
            (_, t) => format!("¿{t}?"),
        }
    }

    /// La velocidad en unidades de 500 kbit/s (como la pide radiotap), sólo para las viejas.
    pub fn tasa_500k(&self) -> Option<u8> {
        const VIEJAS: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
        (!self.ht && self.tasa < 12).then(|| VIEJAS[self.tasa as usize])
    }
}

// ---------------------------------------------------------------------------------------------
// El estado del PHY: 32 bytes que el chip agrega con lo que midió de la señal
// (`struct rtl8723au_phy_stats` del kernel). Los campos cambian de significado según la trama
// haya sido CCK (802.11b, 1-11 Mbit/s) u OFDM (802.11g/n).
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EstadoPhy {
    /// Byte 0: la ganancia que usó el camino A en OFDM (7 bits).
    pub ganancia_ofdm: u8,
    /// Byte 4: en OFDM, la potencia total medida ("pwdb_all"); en CCK, la calidad de la señal.
    pub potencia_o_calidad: u8,
    /// Byte 5: en CCK, el reporte del AGC: bits 7:5 = LNA, bits 4:0 = VGA (ver `senal_cck_*`).
    pub agc_cck: u8,
    /// Bytes 15: relación señal/ruido del camino A en OFDM (en medios dB).
    pub snr: u8,
    /// Byte 27, bit 1: guarda corta (HT).
    pub guarda_corta: bool,
}

impl EstadoPhy {
    pub fn desarmar(b: &[u8]) -> Option<EstadoPhy> {
        if b.len() < 28 {
            return None;
        }
        Some(EstadoPhy {
            ganancia_ofdm: b[0] & 0x7f,
            potencia_o_calidad: b[4],
            agc_cck: b[5],
            snr: b[15],
            guarda_corta: b[27] & 0x02 != 0,
        })
    }

    pub fn lna(&self) -> u8 {
        self.agc_cck >> 5
    }
    pub fn vga(&self) -> u8 {
        self.agc_cck & 0x1f
    }
}

/// La señal de una trama CCK como la calcula rtl8xxxu (`rtl8188e_cck_rssi`), que es la que muestran
/// los programas: una ganancia fija por cada estado del LNA (el amplificador de bajo ruido, 8
/// estados) menos 2 dB por cada paso del VGA (el amplificador variable, 32 pasos). Para chips
/// "cut" anteriores al I, como el de la antena (rev D), usa la segunda tabla.
pub fn senal_cck_kernel(phy: &EstadoPhy) -> i32 {
    const TABLA_TSMC: [i32; 8] = [29, 20, 12, 3, -6, -15, -24, -33]; // "sólo usa LNA 3 y 7"
    TABLA_TSMC[phy.lna() as usize] - 2 * phy.vga() as i32
}

/// La misma cuenta según el driver viejo de Realtek (r8188eu, `odm_RxPhyStatus92CSeries_Parsing`,
/// con "cck_highpwr" prendido como deja la tabla del baseband). Para comparar: en los estados de
/// LNA que se usan da 7 dB menos que la del kernel, pero la misma forma.
pub fn senal_cck_realtek(phy: &EstadoPhy) -> i32 {
    let vga = phy.vga() as i32;
    let base = match phy.lna() {
        7 => -100 + 2 * (27 - vga.min(27)),
        6 => -48 + 2 * (2 - vga),
        5 => -42 + 2 * (7 - vga),
        4 => -36 + 2 * (7 - vga),
        3 => -24 + 2 * (7 - vga),
        2 => -12 + 2 * (5 - vga),
        1 => 8 - 2 * vga,
        _ => 14 - 2 * vga,
    };
    base + 6
}

/// La señal de una trama OFDM/HT: el chip ya la mide entera, en medios dB por encima de -110.
pub fn senal_ofdm(phy: &EstadoPhy) -> i32 {
    ((phy.potencia_o_calidad >> 1) & 0x7f) as i32 - 110
}

/// La señal en dBm como la informaría rtl8xxxu.
pub fn senal(d: &Descriptor, phy: &EstadoPhy) -> i32 {
    if d.es_cck() {
        senal_cck_kernel(phy)
    } else {
        senal_ofdm(phy)
    }
}

/// Por encima de esto, la calidad CCK (byte 4 del estado del PHY, más bajo = mejor) dice que la
/// señal llegó saturada y el reporte de ganancia no sirve para estimar la potencia. Medido con la
/// antena (docs/NOTAS.md §9): las tramas sanas dan 7-10 (39 una red de otro canal) y las "caídas"
/// 55-151. El driver viejo de Realtek ya consideraba "calidad 0" a todo lo de 64 para arriba.
pub const CALIDAD_CCK_DUDOSA: u8 = 50;

/// ¿Se puede creer la señal de esta trama? Las OFDM siempre (el chip mide la potencia); las CCK,
/// sólo si llegaron limpias. rtl8xxxu no lo mira, y por eso a veces da -95 dBm con el router al lado.
pub fn senal_confiable(d: &Descriptor, phy: &EstadoPhy) -> bool {
    !d.es_cck() || phy.potencia_o_calidad <= CALIDAD_CCK_DUDOSA
}

// ---------------------------------------------------------------------------------------------
// El FCS: los últimos 4 bytes de toda trama 802.11 son un CRC-32 (el mismo de Ethernet y de
// zip) de todo lo anterior. Lo verificamos nosotros, aparte de lo que diga el chip.
// ---------------------------------------------------------------------------------------------

const fn tabla_crc32() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            // 0xedb88320 es el polinomio del CRC-32 "al revés" (se procesa el bit bajo primero).
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}
static TABLA_CRC32: [u32; 256] = tabla_crc32();

pub fn crc32(datos: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in datos {
        c = TABLA_CRC32[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

/// ¿El FCS del final coincide con el CRC del resto? `trama` incluye los 4 bytes del FCS.
pub fn fcs_bien(trama: &[u8]) -> bool {
    if trama.len() < 4 {
        return false;
    }
    let (resto, fcs) = trama.split_at(trama.len() - 4);
    crc32(resto) == u32::from_le_bytes([fcs[0], fcs[1], fcs[2], fcs[3]])
}

// ---------------------------------------------------------------------------------------------
// Desarmar una transferencia completa
// ---------------------------------------------------------------------------------------------

/// Un pedazo de lo que trajo una transferencia.
pub struct Pieza<'a> {
    pub d: Descriptor,
    /// Los bytes del estado del PHY (si vinieron).
    pub phy: Option<&'a [u8]>,
    /// La trama 802.11 con el FCS al final (o el cuerpo del reporte, si `d.reporte != 0`).
    pub datos: &'a [u8],
}

#[derive(Debug, Default, PartialEq)]
pub struct Resumen {
    pub piezas: usize,
    /// Bytes que sobraron al final sin formar un descriptor completo.
    pub sobrantes: usize,
    /// Un descriptor decía más bytes de los que llegaron, o un largo imposible.
    pub roto: bool,
}

/// Recorre una transferencia y llama a `f` por cada trama (o reporte) que trae. Si el chip junta
/// varias (no lo pedimos, pero por las dudas) cada una empieza alineada a 128 bytes, como en el
/// kernel (`rtl8xxxu_parse_rxdesc16`).
///
/// Ojo: en el 8188E el campo "cuántas tramas" (palabra 2) no es confiable cuando no se juntan:
/// la antena real manda, por ejemplo, 0x50 con una sola trama adentro. Como el kernel, se sigue
/// sólo mientras haya bytes para otro descriptor.
pub fn desarmar<'a>(transferencia: &'a [u8], mut f: impl FnMut(Pieza<'a>)) -> Resumen {
    let mut r = Resumen::default();
    let mut desde = 0;
    let mut quedan: Option<usize> = None;
    while desde + LARGO_DESCRIPTOR <= transferencia.len() {
        let resto = &transferencia[desde..];
        let Some(d) = Descriptor::desarmar(resto) else {
            break;
        };
        let total = d.largo_total();
        if d.largo == 0 || total > resto.len() {
            r.roto = true;
            return r;
        }
        let quedan_aca = *quedan.get_or_insert(d.cantidad.max(1) as usize);
        let inicio_phy = LARGO_DESCRIPTOR;
        let inicio_trama = inicio_phy + d.largo_phy + d.relleno;
        let phy =
            (d.con_phy && d.largo_phy > 0).then(|| &resto[inicio_phy..inicio_phy + d.largo_phy]);
        f(Pieza {
            d,
            phy,
            datos: &resto[inicio_trama..inicio_trama + d.largo],
        });
        r.piezas += 1;
        if quedan_aca <= 1 {
            desde += total;
            break;
        }
        quedan = Some(quedan_aca - 1);
        let alineado = total.div_ceil(128) * 128;
        if alineado + LARGO_DESCRIPTOR > resto.len() {
            desde += total; // no entra otra: lo que queda es relleno
            break;
        }
        desde += alineado;
    }
    r.sobrantes = transferencia.len().saturating_sub(desde);
    r
}

// Las pruebas de otros módulos también arman descriptores y beacons.
#[cfg(test)]
pub use pruebas::{beacon_con_fcs, descriptor};

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Arma un descriptor como lo haría el chip.
    pub fn descriptor(
        largo: usize,
        phy8: u32,
        tasa: u32,
        ht: bool,
        crc_malo: bool,
        tsf: u32,
    ) -> [u8; 24] {
        let p0 =
            largo as u32 | ((crc_malo as u32) << 14) | (phy8 << 16) | (((phy8 > 0) as u32) << 26);
        let p2: u32 = 1 << 16; // una trama
        let p3 = tasa | ((ht as u32) << 6);
        let mut d = [0u8; 24];
        d[0..4].copy_from_slice(&p0.to_le_bytes());
        d[8..12].copy_from_slice(&p2.to_le_bytes());
        d[12..16].copy_from_slice(&p3.to_le_bytes());
        d[20..24].copy_from_slice(&tsf.to_le_bytes());
        d
    }

    /// Un beacon mínimo con FCS correcto.
    pub fn beacon_con_fcs() -> Vec<u8> {
        let mut t = vec![0x80, 0x00, 0x00, 0x00];
        t.extend_from_slice(&[0xff; 6]);
        t.extend_from_slice(&[0x02, 0x00, 0x00, 0x11, 0x22, 0x33]);
        t.extend_from_slice(&[0x02, 0x00, 0x00, 0x11, 0x22, 0x33]);
        t.extend_from_slice(&[0x10, 0x00]);
        t.extend_from_slice(&[0; 8]); // timestamp
        t.extend_from_slice(&[0x64, 0x00, 0x11, 0x04]); // intervalo, capacidades
        t.extend_from_slice(&[0x00, 0x04, b'c', b'a', b's', b'a']); // SSID "casa"
        t.extend_from_slice(&[0x03, 0x01, 0x0b]); // canal 11
        let fcs = crc32(&t);
        t.extend_from_slice(&fcs.to_le_bytes());
        t
    }

    #[test]
    fn crc32_conocido() {
        // El valor de prueba clásico del CRC-32.
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert!(fcs_bien(&beacon_con_fcs()));
        let mut danada = beacon_con_fcs();
        danada[30] ^= 0x01;
        assert!(!fcs_bien(&danada));
    }

    #[test]
    fn desarma_una_trama() {
        let trama = beacon_con_fcs();
        let mut t = descriptor(trama.len(), 4, 0, false, false, 123_456).to_vec();
        let mut phy = [0u8; 32];
        phy[5] = (3 << 5) | 9; // LNA 3, VGA 9
        t.extend_from_slice(&phy);
        t.extend_from_slice(&trama);
        let mut vistas = Vec::new();
        let r = desarmar(&t, |p| {
            vistas.push((p.d, p.phy.map(|x| x.to_vec()), p.datos.to_vec()))
        });
        assert_eq!(
            r,
            Resumen {
                piezas: 1,
                sobrantes: 0,
                roto: false
            }
        );
        let (d, phy, datos) = &vistas[0];
        assert_eq!(d.largo, trama.len());
        assert_eq!(d.tsf, 123_456);
        assert_eq!(d.tasa_texto(), "1M");
        assert!(d.es_cck() && !d.crc_malo);
        assert_eq!(datos, &trama);
        let phy = EstadoPhy::desarmar(phy.as_ref().unwrap()).unwrap();
        assert_eq!((phy.lna(), phy.vga()), (3, 9));
        assert_eq!(senal(d, &phy), -15);
    }

    /// Lo que mandó la antena real en la primera prueba: "80 tramas" en la palabra 2, pero una
    /// sola que llena la transferencia entera. No tiene que pasarse del final.
    #[test]
    fn cantidad_mentirosa() {
        let trama = beacon_con_fcs();
        let mut d = descriptor(trama.len(), 4, 0, false, false, 0);
        d[10] = 0x50; // palabra 2, bits 23:16
        let mut t = d.to_vec();
        t.extend_from_slice(&[0u8; 32]);
        t.extend_from_slice(&trama);
        let r = desarmar(&t, |p| assert_eq!(p.datos, &trama[..]));
        assert_eq!(
            r,
            Resumen {
                piezas: 1,
                sobrantes: 0,
                roto: false
            }
        );
        // Con unos bytes de relleno al final, tampoco.
        t.extend_from_slice(&[0u8; 40]);
        let r = desarmar(&t, |_| {});
        assert_eq!((r.piezas, r.roto), (1, false));
    }

    /// Dos tramas juntas de verdad: la segunda empieza en el próximo múltiplo de 128.
    #[test]
    fn dos_tramas_juntas() {
        let trama = beacon_con_fcs();
        let mut d = descriptor(trama.len(), 4, 0, false, false, 7);
        d[10] = 2;
        let mut t = d.to_vec();
        t.extend_from_slice(&[0u8; 32]);
        t.extend_from_slice(&trama);
        t.resize(t.len().div_ceil(128) * 128, 0);
        t.extend_from_slice(&d);
        t.extend_from_slice(&[0u8; 32]);
        t.extend_from_slice(&trama);
        let mut vistas = 0;
        let r = desarmar(&t, |p| {
            assert_eq!(p.datos, &trama[..]);
            vistas += 1;
        });
        assert_eq!((vistas, r.piezas, r.roto, r.sobrantes), (2, 2, false, 0));
    }

    #[test]
    fn transferencia_cortada() {
        let trama = beacon_con_fcs();
        let mut t = descriptor(trama.len(), 4, 0, false, false, 0).to_vec();
        t.extend_from_slice(&[0u8; 32]);
        t.extend_from_slice(&trama[..10]);
        let r = desarmar(&t, |_| panic!("no debería entregar nada"));
        assert!(r.roto);
    }

    #[test]
    fn tasas() {
        let d = |tasa, ht| Descriptor::desarmar(&descriptor(10, 0, tasa, ht, false, 0)).unwrap();
        assert_eq!(d(11, false).tasa_texto(), "54M");
        assert_eq!(d(19, true).tasa_texto(), "MCS7");
        // Lo que hace protestar a mac80211: HT con la tasa 9 (36M) -> rate_idx = 9 - 12 = 253 en un u8.
        assert!(d(9, true).tasa_imposible());
        assert!(!d(9, false).tasa_imposible());
    }

    /// -95 dBm es justo el piso de la fórmula: LNA 7 y VGA 31, la ganancia máxima.
    #[test]
    fn senales_cck() {
        let phy = |lna: u8, vga: u8| EstadoPhy {
            ganancia_ofdm: 0,
            potencia_o_calidad: 0,
            agc_cck: (lna << 5) | vga,
            snr: 0,
            guarda_corta: false,
        };
        assert_eq!(senal_cck_kernel(&phy(7, 31)), -95);
        assert_eq!(senal_cck_kernel(&phy(7, 16)), -65);
        assert_eq!(senal_cck_kernel(&phy(3, 9)), -15);
        assert_eq!(senal_cck_kernel(&phy(3, 17)), -31);
        // El driver viejo de Realtek: 7 dB menos en los estados que usa el chip.
        assert_eq!(
            senal_cck_realtek(&phy(3, 7)),
            senal_cck_kernel(&phy(3, 7)) - 7
        );
        assert_eq!(
            senal_cck_realtek(&phy(7, 20)),
            senal_cck_kernel(&phy(7, 20)) - 7
        );
    }

    #[test]
    fn senal_dudosa_solo_en_cck_sucia() {
        let d = |tasa| Descriptor::desarmar(&descriptor(100, 4, tasa, false, false, 0)).unwrap();
        let phy = |calidad: u8| {
            let mut b = [0u8; 32];
            b[4] = calidad;
            EstadoPhy::desarmar(&b).unwrap()
        };
        assert!(senal_confiable(&d(0), &phy(7))); // CCK limpia
        assert!(!senal_confiable(&d(0), &phy(94))); // CCK saturada
        assert!(senal_confiable(&d(4), &phy(94))); // OFDM: el byte 4 es la potencia
    }

    #[test]
    fn senal_ofdm_como_el_kernel() {
        let mut b = [0u8; 32];
        b[4] = 2 * 80; // pwdb_all
        let phy = EstadoPhy::desarmar(&b).unwrap();
        assert_eq!(senal_ofdm(&phy), -30);
    }
}
