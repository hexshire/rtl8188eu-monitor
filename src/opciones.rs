// SPDX-License-Identifier: GPL-2.0-only
//! Las opciones de la línea de comandos.

use crate::panel::PUERTO;
use std::io;

#[derive(Clone, Copy, PartialEq)]
pub enum Modo {
    /// Una línea por trama.
    Lista,
    /// Sólo el resumen cada 10 s.
    Resumen,
    /// Juntar datos de señal (docs/NOTAS.md §9).
    Senal,
    /// Ser una interfaz de red en modo monitor (y un resumen cada minuto).
    Interfaz,
    /// Mostrar todo en el panel web (y un resumen cada minuto).
    Panel,
}

pub struct Opciones {
    pub canales: Vec<u8>,
    pub segundos: Option<u64>,
    pub ms_por_canal: u64,
    pub pcap: Option<String>,
    pub modo: Modo,
    pub crudo: bool,
    /// Para `interfaz`: el nombre de la interfaz, el socket de control, y a los cuántos
    /// segundos sin recibir nada se da por trabada la antena (0 = nunca).
    pub nombre: String,
    pub control: Option<String>,
    pub sin_tramas: u64,
    /// El puerto del panel web (None = sin panel), y si es una demostración sin la antena.
    pub panel: Option<u16>,
    pub demo: bool,
}

pub fn leer_canales(s: &str) -> io::Result<Vec<u8>> {
    let malo = || io::Error::other(format!("canales \"{s}\": usá 11, 1,6,11, 1-13 o todos"));
    if s == "todos" {
        return Ok((1..=13).collect());
    }
    let mut v = Vec::new();
    for parte in s.split(',') {
        if let Some((a, b)) = parte.split_once('-') {
            let (a, b): (u8, u8) = (
                a.parse().map_err(|_| malo())?,
                b.parse().map_err(|_| malo())?,
            );
            v.extend(a..=b);
        } else {
            v.push(parte.parse().map_err(|_| malo())?);
        }
    }
    if v.is_empty() || v.iter().any(|c| !(1..=14).contains(c)) {
        return Err(malo());
    }
    Ok(v)
}

impl Opciones {
    pub fn leer(args: &[String], modo: Modo) -> io::Result<Opciones> {
        let mut o = Opciones {
            canales: if modo == Modo::Panel {
                (1..=13).collect()
            } else {
                vec![11]
            },
            segundos: if modo == Modo::Senal { Some(120) } else { None },
            ms_por_canal: 250,
            pcap: None,
            modo,
            crudo: false,
            nombre: "rtlmon0".into(),
            control: Some("/run/rtl8188eu.sock".into()),
            sin_tramas: if modo == Modo::Interfaz { 60 } else { 0 },
            panel: (modo == Modo::Panel).then_some(PUERTO),
            demo: false,
        };
        let mut sueltos = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let siguiente = || {
                args.get(i + 1)
                    .cloned()
                    .ok_or_else(|| io::Error::other(format!("{} necesita un valor", args[i])))
            };
            match args[i].as_str() {
                "--ms" => {
                    o.ms_por_canal = siguiente()?
                        .parse()
                        .map_err(|_| io::Error::other("--ms: un número"))?;
                    i += 1;
                }
                "--pcap" => {
                    o.pcap = Some(siguiente()?);
                    i += 1;
                }
                "--nombre" => {
                    o.nombre = siguiente()?;
                    i += 1;
                }
                "--control" => {
                    o.control = Some(siguiente()?);
                    i += 1;
                }
                "--sin-tramas" => {
                    o.sin_tramas = siguiente()?
                        .parse()
                        .map_err(|_| io::Error::other("--sin-tramas: un número de segundos"))?;
                    i += 1;
                }
                "--resumen" => {
                    if modo == Modo::Lista {
                        o.modo = Modo::Resumen;
                    }
                }
                "--panel" | "--puerto" => {
                    let p = siguiente()?
                        .parse()
                        .map_err(|_| io::Error::other("--panel: un puerto, por ejemplo 8188"))?;
                    o.panel = Some(p);
                    i += 1;
                }
                "--demo" => o.demo = true,
                "--crudo" => o.crudo = true,
                otro => sueltos.push(otro.to_string()),
            }
            i += 1;
        }
        if let Some(c) = sueltos.first() {
            o.canales = leer_canales(c)?;
        }
        if let Some(s) = sueltos.get(1) {
            let s: u64 = s
                .parse()
                .map_err(|_| io::Error::other("los segundos tienen que ser un número"))?;
            o.segundos = (s > 0).then_some(s);
        }
        if modo == Modo::Senal && o.canales.len() > 1 {
            return Err(io::Error::other(
                "para medir la señal hay que quedarse en un solo canal",
            ));
        }
        Ok(o)
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn canales() {
        assert_eq!(leer_canales("11").unwrap(), vec![11]);
        assert_eq!(leer_canales("1,6,11").unwrap(), vec![1, 6, 11]);
        assert_eq!(leer_canales("1-3,11").unwrap(), vec![1, 2, 3, 11]);
        assert_eq!(leer_canales("todos").unwrap().len(), 13);
        assert!(leer_canales("15").is_err());
        assert!(leer_canales("0").is_err());
        assert!(leer_canales("a").is_err());
    }

    #[test]
    fn opciones_de_interfaz() {
        let a = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let o = Opciones::leer(&a(&[]), Modo::Interfaz).unwrap();
        assert_eq!((o.nombre.as_str(), o.sin_tramas), ("rtlmon0", 60));
        assert_eq!(o.control.as_deref(), Some("/run/rtl8188eu.sock"));
        assert_eq!((o.canales, o.segundos), (vec![11], None));
        let o = Opciones::leer(
            &a(&["1-13", "30", "--nombre", "mon1", "--sin-tramas", "0"]),
            Modo::Interfaz,
        )
        .unwrap();
        assert_eq!((o.canales.len(), o.segundos), (13, Some(30)));
        assert_eq!((o.nombre.as_str(), o.sin_tramas), ("mon1", 0));
        assert_eq!(
            o.panel, None,
            "la interfaz va sin panel, salvo que se lo pidan"
        );
        let o = Opciones::leer(&a(&["--panel", "9000"]), Modo::Interfaz).unwrap();
        assert_eq!(o.panel, Some(9000));
        assert_eq!(Opciones::leer(&a(&[]), Modo::Lista).unwrap().sin_tramas, 0);
        let o = Opciones::leer(&a(&["--demo"]), Modo::Panel).unwrap();
        assert_eq!((o.panel, o.demo, o.canales.len()), (Some(PUERTO), true, 13));
    }
}
