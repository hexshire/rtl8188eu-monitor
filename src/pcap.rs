// SPDX-License-Identifier: GPL-2.0-only
//! Guardar lo que se escucha en un archivo .pcap, el formato de tcpdump y Wireshark. Cada trama
//! va precedida por un encabezado "radiotap": la forma estándar de anotar cómo llegó (canal,
//! señal, velocidad, si el FCS está bien). Es lo mismo que entrega el kernel en modo monitor.
//!
//! Formato pcap: 24 bytes de encabezado de archivo, y por cada paquete 16 bytes (hora, largo) y
//! los datos. Radiotap: 8 bytes (versión, largo, qué campos vienen) y los campos, cada uno
//! alineado a su tamaño.

use crate::ieee80211::frecuencia;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::time::{SystemTime, UNIX_EPOCH};

/// "IEEE 802.11 con radiotap" en la lista de tipos de enlace de pcap.
const LINKTYPE_RADIOTAP: u32 = 127;

pub struct Pcap {
    archivo: BufWriter<File>,
}

/// Lo que va en el encabezado radiotap de una trama.
pub struct Anotacion {
    /// Reloj del chip en µs (TSFT).
    pub tsf: u64,
    pub canal: u8,
    pub senal_dbm: Option<i8>,
    /// Velocidad en unidades de 500 kbit/s (para 802.11b/g); None si es HT.
    pub tasa_500k: Option<u8>,
    /// Para HT: índice MCS, 40 MHz, guarda corta.
    pub mcs: Option<(u8, bool, bool)>,
    pub cck: bool,
    pub preambulo_corto: bool,
    pub fcs_mal: bool,
}

impl Pcap {
    pub fn crear(ruta: &str) -> io::Result<Pcap> {
        let mut archivo = BufWriter::new(File::create(ruta)?);
        let mut h = Vec::with_capacity(24);
        h.extend_from_slice(&0xa1b2_c3d4u32.to_le_bytes()); // "pcap, microsegundos"
        h.extend_from_slice(&2u16.to_le_bytes()); // versión 2.4
        h.extend_from_slice(&4u16.to_le_bytes());
        h.extend_from_slice(&0i32.to_le_bytes()); // zona horaria
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&65535u32.to_le_bytes()); // largo máximo
        h.extend_from_slice(&LINKTYPE_RADIOTAP.to_le_bytes());
        archivo.write_all(&h)?;
        Ok(Pcap { archivo })
    }

    /// `trama` es la trama 802.11 con el FCS al final.
    pub fn escribir(&mut self, a: &Anotacion, trama: &[u8]) -> io::Result<()> {
        let rt = radiotap(a);
        let ahora = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let largo = (rt.len() + trama.len()) as u32;
        let mut p = Vec::with_capacity(16);
        p.extend_from_slice(&(ahora.as_secs() as u32).to_le_bytes());
        p.extend_from_slice(&ahora.subsec_micros().to_le_bytes());
        p.extend_from_slice(&largo.to_le_bytes());
        p.extend_from_slice(&largo.to_le_bytes());
        self.archivo.write_all(&p)?;
        self.archivo.write_all(&rt)?;
        self.archivo.write_all(trama)
    }

    pub fn cerrar(mut self) -> io::Result<()> {
        self.archivo.flush()
    }
}

/// Arma el encabezado radiotap. Los campos van en orden de número de bit, y cada uno alineado
/// a su tamaño contando desde el principio del encabezado.
pub fn radiotap(a: &Anotacion) -> Vec<u8> {
    let mut v = vec![0u8, 0, 0, 0, 0, 0, 0, 0]; // versión, relleno, largo (2), presentes (4)
    let mut presentes = 0u32;
    let alinear = |v: &mut Vec<u8>, n: usize| {
        while v.len() % n != 0 {
            v.push(0);
        }
    };
    // bit 0: TSFT, 8 bytes
    presentes |= 1 << 0;
    alinear(&mut v, 8);
    v.extend_from_slice(&a.tsf.to_le_bytes());
    // bit 1: banderas. 0x02 preámbulo corto, 0x10 "trae FCS al final", 0x40 "FCS malo".
    presentes |= 1 << 1;
    v.push(0x10 | if a.preambulo_corto { 0x02 } else { 0 } | if a.fcs_mal { 0x40 } else { 0 });
    // bit 2: velocidad (sólo 802.11b/g)
    if let Some(t) = a.tasa_500k {
        presentes |= 1 << 2;
        v.push(t);
    }
    // bit 3: canal = frecuencia (2 bytes) + banderas (2 bytes): 0x80 2 GHz, 0x20 CCK, 0x40 OFDM
    presentes |= 1 << 3;
    alinear(&mut v, 2);
    v.extend_from_slice(&frecuencia(a.canal).to_le_bytes());
    let banderas_canal: u16 = 0x0080 | if a.cck { 0x0020 } else { 0x0040 };
    v.extend_from_slice(&banderas_canal.to_le_bytes());
    // bit 5: señal en dBm, 1 byte con signo
    if let Some(s) = a.senal_dbm {
        presentes |= 1 << 5;
        v.push(s as u8);
    }
    // bit 19: MCS = qué se sabe, banderas, índice
    if let Some((mcs, ancho40, guarda_corta)) = a.mcs {
        presentes |= 1 << 19;
        v.push(0x01 | 0x02 | 0x04); // se sabe: ancho, índice, guarda
        v.push(ancho40 as u8 | ((guarda_corta as u8) << 2));
        v.push(mcs);
    }
    let largo = v.len() as u16;
    v[2..4].copy_from_slice(&largo.to_le_bytes());
    v[4..8].copy_from_slice(&presentes.to_le_bytes());
    v
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn radiotap_de_un_beacon_cck() {
        let rt = radiotap(&Anotacion {
            tsf: 0x0102_0304_0506_0708,
            canal: 11,
            senal_dbm: Some(-23),
            tasa_500k: Some(2),
            mcs: None,
            cck: true,
            preambulo_corto: false,
            fcs_mal: false,
        });
        // 8 de encabezado + 8 TSFT + 1 banderas + 1 velocidad + 4 canal + 1 señal = 23
        assert_eq!(rt.len(), 23);
        assert_eq!(u16::from_le_bytes([rt[2], rt[3]]), 23);
        assert_eq!(u32::from_le_bytes([rt[4], rt[5], rt[6], rt[7]]), 0b10_1111);
        assert_eq!(rt[16], 0x10);
        assert_eq!(rt[17], 2);
        assert_eq!(u16::from_le_bytes([rt[18], rt[19]]), 2462);
        assert_eq!(rt[22] as i8, -23);
    }

    #[test]
    fn radiotap_ht_con_fcs_malo() {
        let rt = radiotap(&Anotacion {
            tsf: 1,
            canal: 1,
            senal_dbm: None,
            tasa_500k: None,
            mcs: Some((7, false, true)),
            cck: false,
            preambulo_corto: false,
            fcs_mal: true,
        });
        // 8 + 8 + 1 banderas + 1 relleno (canal alineado a 2) + 4 canal + 3 MCS = 25
        assert_eq!(rt.len(), 25);
        assert_eq!(rt[16], 0x50);
        assert_eq!(&rt[22..25], &[0x07, 0x04, 7]);
    }
}
