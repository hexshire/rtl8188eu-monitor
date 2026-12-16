// SPDX-License-Identifier: GPL-2.0-only
//! Las redes WiFi que se oyen cerca, según lo que anuncian en sus beacons. Es lo que muestra el
//! panel: nombre, canal, seguridad, señal y hace cuánto se la oyó.

use crate::ieee80211::{mac_texto, Mac, Trama};
use crate::panel::json_texto;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Una red que no se oye hace este tiempo se saca de la lista.
const OLVIDAR: Duration = Duration::from_secs(120);
/// Tope de redes: alguien puede inventar miles de beacons por segundo.
const MAXIMO: usize = 300;
/// La señal de una red es la mediana de sus últimas lecturas: una sola rara no la mueve.
const LECTURAS: usize = 15;

struct Red {
    ssid: String,
    canal: u8,
    seguridad: &'static str,
    senales: VecDeque<i16>,
    beacons: u64,
    vista: Instant,
}

#[derive(Default)]
pub struct Redes(HashMap<Mac, Red>);

impl Redes {
    /// Anota un beacon (o una respuesta a sondeo) sano. `canal` es en el que se lo oyó.
    pub fn anotar(&mut self, t: &Trama, canal: u8, dbm: Option<i32>, ahora: Instant) {
        let Some(bssid) = t.direccion3.filter(|_| t.es_beacon_o_respuesta()) else {
            return;
        };
        if !self.0.contains_key(&bssid) && self.0.len() >= MAXIMO {
            self.0
                .retain(|_, r| ahora.duration_since(r.vista) < OLVIDAR);
            if self.0.len() >= MAXIMO {
                return;
            }
        }
        let anunciado = t.canal_anunciado().filter(|c| (1..=14).contains(c));
        let r = self.0.entry(bssid).or_insert_with(|| Red {
            ssid: String::new(),
            canal: anunciado.unwrap_or(canal),
            seguridad: t.seguridad(),
            senales: VecDeque::new(),
            beacons: 0,
            vista: ahora,
        });
        // Las redes ocultas mandan el nombre vacío (o en ceros) en el beacon, pero lo dicen al
        // contestar un sondeo: el que se supo una vez se conserva.
        if let Some(n) = t.ssid().filter(|n| n.chars().any(|c| c != '\0')) {
            r.ssid = n;
        }
        r.canal = anunciado.unwrap_or(r.canal);
        r.seguridad = t.seguridad();
        r.beacons += 1;
        r.vista = ahora;
        // Desde un canal vecino se la oye más bajo de lo que es: sólo cuenta en el suyo.
        if let Some(x) = dbm.filter(|_| r.canal == canal) {
            if r.senales.len() >= LECTURAS {
                r.senales.pop_front();
            }
            r.senales.push_back(x as i16);
        }
    }

    /// La lista en JSON, de la más fuerte a la más débil.
    pub fn json(&mut self, ahora: Instant) -> String {
        self.0
            .retain(|_, r| ahora.duration_since(r.vista) < OLVIDAR);
        let mut v: Vec<(Option<i16>, &Mac, &Red)> = self
            .0
            .iter()
            .map(|(m, r)| (mediana(&r.senales), m, r))
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
        let filas: Vec<String> = v
            .iter()
            .map(|(senal, m, r)| {
                format!(
                    "{{\"ssid\":{},\"bssid\":\"{}\",\"canal\":{},\"seguridad\":\"{}\",\"senal\":{},\"beacons\":{},\"hace\":{}}}",
                    json_texto(&r.ssid),
                    mac_texto(m),
                    r.canal,
                    r.seguridad,
                    senal.map_or("null".into(), |s| s.to_string()),
                    r.beacons,
                    ahora.duration_since(r.vista).as_secs()
                )
            })
            .collect();
        format!("[{}]", filas.join(","))
    }
}

fn mediana(v: &VecDeque<i16>) -> Option<i16> {
    let mut o: Vec<i16> = v.iter().copied().collect();
    o.sort_unstable();
    o.get(o.len() / 2).copied()
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::demo::beacon;

    const A: Mac = [0x02, 0, 0, 0, 0, 1];

    fn anotar(r: &mut Redes, b: &[u8], canal: u8, dbm: i32, t: Instant) {
        r.anotar(
            &Trama::desarmar(&b[..b.len() - 4]).unwrap(),
            canal,
            Some(dbm),
            t,
        );
    }

    #[test]
    fn lista_de_redes() {
        let (mut r, t) = (Redes::default(), Instant::now());
        let a = beacon(&A, "Una \"red\"\n", 6, "wpa2", 1, 0);
        for dbm in [-50, -52, -90] {
            anotar(&mut r, &a, 6, dbm, t);
        }
        anotar(&mut r, &a, 7, -99, t); // de un canal vecino: no cuenta para la señal
        let b = beacon(&[0x02, 0, 0, 0, 0, 2], "Otra", 1, "abierta", 1, 0);
        anotar(&mut r, &b, 1, -40, t);
        let j = r.json(t);
        assert!(
            j.starts_with("[{\"ssid\":\"Otra\""),
            "primero la más fuerte: {j}"
        );
        assert!(
            j.contains("\"ssid\":\"Una \\\"red\\\"\\u000a\""),
            "escapado: {j}"
        );
        assert!(
            j.contains("\"seguridad\":\"wpa2\",\"senal\":-52,\"beacons\":4"),
            "{j}"
        );
        assert_eq!(
            r.json(t + OLVIDAR),
            "[]",
            "las que no se oyen más se olvidan"
        );
    }

    #[test]
    fn red_oculta_que_dice_su_nombre() {
        let (mut r, t) = (Redes::default(), Instant::now());
        anotar(&mut r, &beacon(&A, "", 6, "wpa3", 1, 0), 6, -50, t);
        assert!(r.json(t).contains("\"ssid\":\"\""));
        anotar(&mut r, &beacon(&A, "Escondida", 6, "wpa3", 2, 0), 6, -50, t);
        anotar(&mut r, &beacon(&A, "", 6, "wpa3", 3, 0), 6, -50, t);
        assert!(r.json(t).contains("\"ssid\":\"Escondida\""));
    }

    #[test]
    fn una_lluvia_de_redes_no_llena_la_memoria() {
        let (mut r, t) = (Redes::default(), Instant::now());
        for i in 0..2000u16 {
            let m = [0x02, 0, 0, 0, (i >> 8) as u8, i as u8];
            anotar(&mut r, &beacon(&m, "x", 6, "abierta", 1, 0), 6, -50, t);
        }
        assert_eq!(r.0.len(), MAXIMO);
    }
}
