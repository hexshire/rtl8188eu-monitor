// SPDX-License-Identifier: GPL-2.0-only
// Derivado del driver rtl8xxxu de Linux:
//   Copyright (c) 2014 - 2017 Jes Sorensen <Jes.Sorensen@gmail.com>
//   Partes: Copyright (c) 2007 - 2011 Realtek Corporation. All rights reserved.
//! El eFuse: una memoria chiquita que se graba UNA vez en la fábrica (cada bit es un fusible que
//! se quema). Ahí están la MAC, los IDs USB, los nombres, y las calibraciones de esa placa en
//! particular: la potencia por canal y el ajuste fino del cristal.
//!
//! Como cada bit se graba una sola vez, el eFuse no guarda una copia "plana" de los datos sino
//! una lista de parches: "en la sección N, estas palabras valen tanto". Si la fábrica se equivoca,
//! agrega un parche nuevo más adelante que pisa al viejo. Hay que leer la lista entera y armar el
//! "mapa lógico" de 512 bytes (docs/NOTAS.md §3).

use std::io;

pub const LARGO_MAPA: usize = 512;

/// Arma el mapa lógico leyendo el eFuse físico byte a byte con `leer(dirección)`.
///
/// Formato de cada parche:
/// - encabezado de 1 byte: 4 bits de sección (0-15) y 4 bits de "palabras que NO vienen";
/// - o, si los 5 bits de abajo son 01111, encabezado largo de 2 bytes (para secciones 16 o más):
///   3 bits de sección en el primero, 4 más en el segundo, y la máscara de palabras;
/// - después, 2 bytes por cada palabra presente (bit en 0 = la palabra viene).
///
/// Cada sección son 8 bytes (4 palabras) del mapa lógico. 0xff como encabezado = fin.
pub fn decodificar(mut leer: impl FnMut(u16) -> io::Result<u8>) -> io::Result<[u8; LARGO_MAPA]> {
    let mut mapa = [0xffu8; LARGO_MAPA];
    let mut fisico: u16 = 0;
    while (fisico as usize) < LARGO_MAPA {
        let encabezado = leer(fisico)?;
        fisico += 1;
        if encabezado == 0xff {
            break;
        }
        let (seccion, palabras_ausentes) = if encabezado & 0x1f == 0x0f {
            let extra = leer(fisico)?;
            fisico += 1;
            if extra & 0x0f == 0x0f {
                continue; // parche vacío: no trae ninguna palabra
            }
            (
                ((encabezado & 0xe0) >> 5) as usize | ((extra & 0xf0) >> 1) as usize,
                extra & 0x0f,
            )
        } else {
            ((encabezado >> 4) as usize, encabezado & 0x0f)
        };
        let mut destino = seccion * 8;
        for palabra in 0..4 {
            if palabras_ausentes & (1 << palabra) != 0 {
                destino += 2;
                continue;
            }
            if destino + 1 >= LARGO_MAPA {
                return Err(io::Error::other(format!(
                    "eFuse roto: un parche apunta afuera del mapa ({destino:#x})"
                )));
            }
            mapa[destino] = leer(fisico)?;
            mapa[destino + 1] = leer(fisico + 1)?;
            fisico += 2;
            destino += 2;
        }
    }
    Ok(mapa)
}

/// Lo que nos interesa del mapa lógico del RTL8188EU (`struct rtl8188eu_efuse` del kernel).
#[derive(Debug)]
pub struct DatosEfuse {
    /// Los primeros 2 bytes tienen que ser 0x8129 ("es un eFuse de Realtek válido").
    pub id_realtek: u16,
    pub mac: [u8; 6],
    /// El ajuste fino del cristal (6 bits): se carga en REG_AFE_XTAL_CTRL al arrancar.
    pub cristal: u8,
    pub termico: u8,
    pub plan_de_canales: u8,
    pub vid: u16,
    pub pid: u16,
    pub fabricante: String,
    pub producto: String,
    pub serie: String,
}

/// Los textos están guardados como descriptores de texto USB: un byte de largo total, un byte 0x03
/// ("es texto") y después las letras (acá, de a un byte).
fn texto_usb(mapa: &[u8], desde: usize) -> String {
    let largo = mapa[desde] as usize;
    if mapa[desde + 1] != 0x03 || largo < 2 || desde + largo > mapa.len() {
        return String::new();
    }
    mapa[desde + 2..desde + largo]
        .iter()
        .take_while(|&&c| c != 0 && c != 0xff)
        .map(|&c| c as char)
        .collect()
}

pub fn interpretar(mapa: &[u8; LARGO_MAPA]) -> DatosEfuse {
    let le16 = |i: usize| u16::from_le_bytes([mapa[i], mapa[i + 1]]);
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&mapa[0xd7..0xdd]);
    DatosEfuse {
        id_realtek: le16(0x00),
        mac,
        cristal: mapa[0xb9] & 0x3f,
        termico: mapa[0xba],
        plan_de_canales: mapa[0xb8],
        vid: le16(0xd0),
        pid: le16(0xd2),
        fabricante: texto_usb(mapa, 0xdd),
        producto: texto_usb(mapa, 0xe6),
        serie: texto_usb(mapa, 0xf3),
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// El mapa lógico de una TL-WN722N v3 de verdad, con otra MAC (sólo las filas que no son
    /// todo 0xff).
    fn mapa_real() -> [u8; LARGO_MAPA] {
        let mut m = [0xffu8; LARGO_MAPA];
        #[rustfmt::skip]
        let filas: [(usize, [u8; 16]); 7] = [
            (0x00, [0x29, 0x81, 0x00, 0x6c, 0x0b, 0x00, 0x00, 0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00]),
            (0xb0, [0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xa2, 0x2f, 0x16, 0x00, 0x00, 0x00, 0x00, 0x00]),
            (0xc0, [0x00, 0x01, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
            (0xd0, [0x57, 0x23, 0x0c, 0x01, 0x43, 0x66, 0x00, 0x02, 0x00, 0x00, 0xaa, 0xbb, 0xcc, 0x09, 0x03, 0x52]),
            (0xe0, [0x65, 0x61, 0x6c, 0x74, 0x65, 0x6b, 0x0d, 0x03, 0x38, 0x30, 0x32, 0x2e, 0x31, 0x31, 0x6e, 0x20]),
            (0xf0, [0x4e, 0x49, 0x43, 0x0c, 0x03, 0x30, 0x30, 0x45, 0x30, 0x34, 0x43, 0x30, 0x30, 0x30, 0x31, 0x00]),
            (0x10, [0x31, 0x31, 0x31, 0x30, 0x30, 0x30, 0x35, 0x35, 0x34, 0x34, 0x34, 0xf1, 0xff, 0xff, 0xff, 0xff]),
        ];
        for (desde, fila) in filas {
            m[desde..desde + 16].copy_from_slice(&fila);
        }
        m
    }

    #[test]
    fn interpreta_una_antena_de_verdad() {
        let d = interpretar(&mapa_real());
        assert_eq!(d.id_realtek, 0x8129);
        assert_eq!(d.mac, [0x02, 0x00, 0x00, 0xaa, 0xbb, 0xcc]);
        assert_eq!((d.vid, d.pid), (0x2357, 0x010c));
        assert_eq!(d.cristal, 0x2f);
        assert_eq!(d.fabricante, "Realtek");
        assert_eq!(d.producto, "802.11n NIC");
        assert_eq!(d.serie, "00E04C0001");
    }

    /// Arma un eFuse físico a partir de un mapa lógico (como haría la fábrica) y comprueba que
    /// `decodificar` lo vuelve a armar igual. Usa encabezados cortos y largos.
    #[test]
    fn decodifica_parches_cortos_y_largos() {
        let logico = mapa_real();
        let mut fisico = Vec::new();
        for seccion in 0..LARGO_MAPA / 8 {
            let datos = &logico[seccion * 8..seccion * 8 + 8];
            let mut ausentes = 0u8;
            for palabra in 0..4 {
                if datos[palabra * 2] == 0xff && datos[palabra * 2 + 1] == 0xff {
                    ausentes |= 1 << palabra;
                }
            }
            if ausentes == 0x0f {
                continue;
            }
            if seccion < 16 {
                fisico.push(((seccion as u8) << 4) | ausentes);
            } else {
                fisico.push((((seccion as u8) & 0x07) << 5) | 0x0f);
                fisico.push((((seccion as u8) & 0x78) << 1) | ausentes);
            }
            for palabra in 0..4 {
                if ausentes & (1 << palabra) == 0 {
                    fisico.extend_from_slice(&datos[palabra * 2..palabra * 2 + 2]);
                }
            }
        }
        fisico.resize(LARGO_MAPA, 0xff);
        let armado = decodificar(|i| Ok(fisico[i as usize])).unwrap();
        assert_eq!(armado, logico);
    }

    #[test]
    fn un_parche_nuevo_pisa_al_viejo() {
        // Sección 0, sólo la palabra 0: primero 0x1234, después corregida a 0x8129.
        let fisico = [0x0e, 0x34, 0x12, 0x0e, 0x29, 0x81, 0xff];
        let m = decodificar(|i| Ok(*fisico.get(i as usize).unwrap_or(&0xff))).unwrap();
        assert_eq!(&m[..2], &[0x29, 0x81]);
    }
}
