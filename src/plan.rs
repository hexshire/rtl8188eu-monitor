// SPDX-License-Identifier: GPL-2.0-only
//! El plan de canales (cuáles se recorren y cuánto tiempo en cada uno), las órdenes que lo cambian
//! mientras se escucha, y en qué canal está la radio en cada momento.

use crate::chip::Antena;
use crate::escucha::Estadisticas;
use crate::monitor;
use crate::opciones::leer_canales;
use std::io;
use std::time::{Duration, Instant};

/// Qué canales se recorren y cuánto tiempo se queda en cada uno. Se puede cambiar mientras se
/// escucha, por el socket de control o desde el panel.
pub struct Plan {
    pub canales: Vec<u8>,
    pub i: usize,
    pub por_canal: Duration,
    /// Cuántas órdenes llegaron (por el socket de control o desde el panel).
    pub ordenes: u64,
}

impl Plan {
    pub fn nuevo(canales: Vec<u8>, ms: u64) -> Plan {
        Plan {
            canales,
            i: 0,
            por_canal: Duration::from_millis(ms.max(20)),
            ordenes: 0,
        }
    }
    pub fn actual(&self) -> u8 {
        self.canales[self.i]
    }
    pub fn salta(&self) -> bool {
        self.canales.len() > 1
    }
    pub fn avanzar(&mut self) -> u8 {
        self.i = (self.i + 1) % self.canales.len();
        self.actual()
    }
    /// Aplica un cambio de canales o de tiempo. Devuelve true si cambiaron los canales.
    pub fn aplicar(&mut self, orden: Orden) -> bool {
        match orden {
            Orden::Canales(v) => {
                self.canales = v;
                self.i = 0;
                true
            }
            Orden::Ms(ms) => {
                self.por_canal = Duration::from_millis(ms);
                false
            }
            Orden::Estado | Orden::Ocupacion => false,
        }
    }
    pub fn texto(&self) -> String {
        if self.salta() {
            format!(
                "canales {:?}, {} ms en cada uno",
                self.canales,
                self.por_canal.as_millis()
            )
        } else {
            format!("canal {}", self.canales[0])
        }
    }
}

/// Una orden que llega por el socket de control o desde el panel.
#[derive(Debug, PartialEq)]
pub enum Orden {
    /// "canal 6" o "canales 1-13": quedarse en uno o recorrer varios (empieza ya por el primero).
    Canales(Vec<u8>),
    /// "ms 200": cuánto tiempo en cada canal.
    Ms(u64),
    /// "estado": devuelve el canal y el resumen.
    Estado,
    /// "ocupacion": qué parte del tiempo estuvo ocupado cada canal desde la última vez que se pidió.
    Ocupacion,
}

pub const ORDENES: &str = "órdenes: canal N | canales LISTA | ms N | estado | ocupacion";

pub fn leer_orden(texto: &str) -> Result<Orden, String> {
    let mut palabras = texto.split_whitespace();
    let (orden, valor) = (palabras.next().unwrap_or(""), palabras.next());
    if palabras.next().is_some() {
        return Err(format!("sobran palabras; {ORDENES}"));
    }
    match (orden, valor) {
        ("canal" | "canales", Some(v)) => leer_canales(v)
            .map(Orden::Canales)
            .map_err(|e| e.to_string()),
        ("ms", Some(v)) => match v.parse::<u64>() {
            Ok(ms) if (20..=60_000).contains(&ms) => Ok(Orden::Ms(ms)),
            _ => Err("ms: un número de 20 a 60000".into()),
        },
        ("estado", None) => Ok(Orden::Estado),
        ("ocupacion" | "ocupación", None) => Ok(Orden::Ocupacion),
        _ => Err(ORDENES.into()),
    }
}

/// Atiende las órdenes que llegaron. `consulta` contesta las que sólo preguntan ("estado" y
/// "ocupacion"). Devuelve true si cambiaron los canales (entonces hay que ir ya al primero).
pub fn atender(
    ctl: &monitor::Control,
    plan: &mut Plan,
    consulta: &mut dyn FnMut(&Orden, &Plan) -> String,
) -> bool {
    let mut cambio = false;
    while let Some((texto, de)) = ctl.recibir() {
        plan.ordenes += 1;
        let respuesta = match leer_orden(&texto) {
            Ok(o @ (Orden::Estado | Orden::Ocupacion)) => consulta(&o, plan),
            Ok(o) => {
                cambio |= plan.aplicar(o);
                format!("ok: {}", plan.texto())
            }
            Err(e) => format!("error: {e}"),
        };
        // Sólo los errores: un programa que salta de canal manda varias órdenes por segundo.
        if respuesta.starts_with("error") {
            println!("control: \"{texto}\" → {respuesta}");
        }
        ctl.responder(&respuesta, &de);
    }
    cambio
}

/// En qué canal está la radio y en cuál estaba antes, con el reloj del chip del momento del
/// cambio: para anotar cada trama con el canal en que empezó a llegar (docs/NOTAS.md §8).
pub struct Sintonia {
    pub canal: u8,
    pub previo: u8,
    pub tsf_cambio: u32,
}

impl Sintonia {
    pub fn cambiar(
        &mut self,
        antena: &Antena,
        nuevo: u8,
        est: &mut Estadisticas,
    ) -> io::Result<()> {
        if nuevo == self.canal {
            return Ok(());
        }
        let t0 = Instant::now();
        // El reloj de justo ANTES de cambiar: lo que empezó a llegar antes es del canal viejo.
        self.tsf_cambio = antena.poner_canal(nuevo)?;
        self.previo = self.canal;
        self.canal = nuevo;
        est.saltos += 1;
        est.ms_saltando += t0.elapsed().as_secs_f64() * 1000.0;
        Ok(())
    }

    /// El canal de una trama según su reloj, y si es el anterior (empezó antes del cambio).
    pub fn de_la_trama(&self, tsf: u32) -> (u8, bool) {
        let anterior = self.previo != self.canal && (tsf.wrapping_sub(self.tsf_cambio) as i32) < 0;
        (if anterior { self.previo } else { self.canal }, anterior)
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn ordenes_del_socket() {
        assert_eq!(leer_orden("canal 6"), Ok(Orden::Canales(vec![6])));
        assert_eq!(leer_orden("canales 1-3"), Ok(Orden::Canales(vec![1, 2, 3])));
        assert_eq!(
            leer_orden(" canales 11,1,11,6 \n"),
            Ok(Orden::Canales(vec![11, 1, 11, 6]))
        );
        assert_eq!(leer_orden("ms 200"), Ok(Orden::Ms(200)));
        assert_eq!(leer_orden("estado"), Ok(Orden::Estado));
        assert_eq!(leer_orden("ocupacion"), Ok(Orden::Ocupacion));
        assert_eq!(leer_orden("ocupación"), Ok(Orden::Ocupacion));
        assert!(leer_orden("ms 5").is_err());
        assert!(leer_orden("canal 15").is_err());
        assert!(leer_orden("canal").is_err());
        assert!(leer_orden("estado ya").is_err());
        assert!(leer_orden("transmitir").is_err());
        assert!(leer_orden("").is_err());
    }

    #[test]
    fn plan_de_canales() {
        let mut p = Plan::nuevo(vec![11, 1, 11, 6], 5);
        assert_eq!(p.por_canal, Duration::from_millis(20), "mínimo 20 ms");
        assert!(p.salta());
        let vuelta: Vec<u8> = (0..5).map(|_| p.avanzar()).collect();
        assert_eq!(vuelta, vec![1, 11, 6, 11, 1]);
        assert_eq!(Plan::nuevo(vec![6], 250).texto(), "canal 6");
        assert_eq!(
            Plan::nuevo(vec![1, 6], 250).texto(),
            "canales [1, 6], 250 ms en cada uno"
        );
    }

    #[test]
    fn canal_de_cada_trama() {
        let s = Sintonia {
            canal: 6,
            previo: 1,
            tsf_cambio: 1000,
        };
        assert_eq!(s.de_la_trama(999), (1, true), "empezó antes del cambio");
        assert_eq!(s.de_la_trama(1000), (6, false));
        assert_eq!(s.de_la_trama(5000), (6, false));
        // El reloj de 32 bits da la vuelta cada ~71 minutos: tiene que seguir andando.
        let s = Sintonia {
            canal: 6,
            previo: 1,
            tsf_cambio: u32::MAX - 10,
        };
        assert_eq!(s.de_la_trama(u32::MAX - 20), (1, true));
        assert_eq!(s.de_la_trama(5), (6, false));
        // Sin cambio todavía: todo es del canal actual.
        let s = Sintonia {
            canal: 11,
            previo: 11,
            tsf_cambio: 1000,
        };
        assert_eq!(s.de_la_trama(10), (11, false));
    }
}
