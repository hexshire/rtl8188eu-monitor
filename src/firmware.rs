// SPDX-License-Identifier: GPL-2.0-only
// Derivado del driver rtl8xxxu de Linux:
//   Copyright (c) 2014 - 2017 Jes Sorensen <Jes.Sorensen@gmail.com>
//   Partes: Copyright (c) 2007 - 2011 Realtek Corporation. All rights reserved.
//! El firmware: un programa para el microcontrolador 8051 que vive dentro del chip. El 8051
//! maneja cosas de tiempo real (ahorro de energía, reportes de transmisión, algunas
//! calibraciones). No es nuestro ni lo entendemos por dentro: es un binario de Realtek que viene
//! en el paquete `linux-firmware` de cualquier distribución, y lo leemos de ahí.
//!
//! El archivo tiene un encabezado de 32 bytes y después el código (docs/NOTAS.md §5).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Donde lo instala linux-firmware. Ubuntu 22.04 lo trae así, sin comprimir.
pub const RUTA: &str = "/lib/firmware/rtlwifi/rtl8188eufw.bin";

pub struct Firmware {
    /// De dónde se leyó (para mostrarlo).
    pub origen: PathBuf,
    /// 0x88e1 para el 8188E: los 12 bits de arriba dicen el chip, los 4 de abajo la variante.
    pub firma: u16,
    pub version: u16,
    pub subversion: u8,
    /// Fecha de compilación tal como viene (mes, día, hora, minuto, en BCD: 0x21 = "21").
    pub fecha: [u8; 4],
    /// El código para la RAM del 8051 (el archivo sin el encabezado).
    pub codigo: Vec<u8>,
}

impl Firmware {
    /// Interpreta el contenido de un archivo de firmware.
    pub fn desde_bytes(origen: PathBuf, b: &[u8]) -> io::Result<Firmware> {
        if b.len() < 32 + 512 {
            return Err(io::Error::other(format!(
                "{}: {} bytes es muy poco para un firmware",
                origen.display(),
                b.len()
            )));
        }
        let firma = u16::from_le_bytes([b[0], b[1]]);
        if firma & 0xfff0 != 0x88e0 {
            return Err(io::Error::other(format!(
                "{}: la firma es {firma:#06x}, y para el RTL8188E tiene que ser 0x88eX",
                origen.display()
            )));
        }
        let codigo = b[32..].to_vec();
        // El encabezado dice cuánto código hay: si no coincide, el archivo está cortado.
        let declarado = u16::from_le_bytes([b[12], b[13]]) as usize;
        if declarado != 0 && declarado != codigo.len() {
            return Err(io::Error::other(format!(
                "{}: el encabezado dice {declarado} bytes de código y hay {}",
                origen.display(),
                codigo.len()
            )));
        }
        Ok(Firmware {
            origen,
            firma,
            version: u16::from_le_bytes([b[4], b[5]]),
            subversion: b[6],
            fecha: [b[8], b[9], b[10], b[11]],
            codigo,
        })
    }

    /// Lee el firmware de linux-firmware. Si la distribución lo trae comprimido (`.zst` o `.xz`,
    /// como hacen las más nuevas), lo descomprime con el programa del sistema: escribir un
    /// descompresor de zstd para no usar crates sería otro proyecto entero.
    pub fn leer() -> io::Result<Firmware> {
        let ruta = Path::new(RUTA);
        if ruta.exists() {
            return Firmware::desde_bytes(ruta.to_path_buf(), &fs::read(ruta)?);
        }
        for (ext, programa) in [("zst", "zstd"), ("xz", "xz")] {
            let comprimido = PathBuf::from(format!("{RUTA}.{ext}"));
            if !comprimido.exists() {
                continue;
            }
            let salida = Command::new(programa)
                .args(["-d", "-c"])
                .arg(&comprimido)
                .output()
                .map_err(|e| {
                    io::Error::other(format!(
                        "{} está comprimido y no pude correr `{programa}` para abrirlo: {e}",
                        comprimido.display()
                    ))
                })?;
            if !salida.status.success() {
                return Err(io::Error::other(format!(
                    "`{programa} -d` falló con {}",
                    comprimido.display()
                )));
            }
            return Firmware::desde_bytes(comprimido, &salida.stdout);
        }
        Err(io::Error::other(format!(
            "no encontré {RUTA} (ni .zst ni .xz): ¿está instalado linux-firmware?"
        )))
    }

    pub fn fecha_texto(&self) -> String {
        // BCD: cada mitad del byte es un dígito decimal (0x21 = 21).
        let [mes, dia, hora, minuto] = self.fecha;
        format!("{dia:02x}/{mes:02x} {hora:02x}:{minuto:02x}")
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    /// El encabezado del rtl8188eufw.bin de Ubuntu 22.04 (13904 bytes, sha256 1241ddbf...),
    /// copiado tal cual: los primeros 34 bytes.
    const ENCABEZADO_REAL: [u8; 34] = [
        0xe1, 0x88, 0x10, 0x00, 0x0b, 0x00, 0x01, 0x00, 0x01, 0x21, 0x11, 0x27, 0x30, 0x36, 0x00,
        0x00, 0x2d, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x02, 0x45,
    ];

    #[test]
    fn lee_el_encabezado_real() {
        let mut archivo = ENCABEZADO_REAL.to_vec();
        archivo.resize(13904, 0);
        let fw = Firmware::desde_bytes("prueba".into(), &archivo).unwrap();
        assert_eq!(fw.firma, 0x88e1);
        assert_eq!((fw.version, fw.subversion), (11, 1));
        assert_eq!(fw.codigo.len(), 13872);
        // La primera instrucción del 8051: 0x02 = LJMP (salto largo) a 0x454e.
        assert_eq!(&fw.codigo[..2], &[0x02, 0x45]);
        assert_eq!(fw.fecha_texto(), "21/01 11:27");
    }

    #[test]
    fn rechaza_otro_chip() {
        let mut archivo = ENCABEZADO_REAL.to_vec();
        archivo[0] = 0xc1; // 0x88c1 = RTL8188C
        archivo[1] = 0x88;
        archivo.resize(13904, 0);
        assert!(Firmware::desde_bytes("prueba".into(), &archivo).is_err());
    }

    #[test]
    fn rechaza_un_archivo_cortado() {
        let mut archivo = ENCABEZADO_REAL.to_vec();
        archivo.resize(10000, 0);
        assert!(Firmware::desde_bytes("prueba".into(), &archivo).is_err());
    }
}
