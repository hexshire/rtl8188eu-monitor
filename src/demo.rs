// SPDX-License-Identifier: GPL-2.0-only
//! Probar sin la antena, con tramas inventadas.

use crate::escucha::{abrir_panel, armar_interfaz, Escucha};
use crate::ieee80211::Mac;
use crate::medidores::OcupacionContinua;
use crate::opciones::Opciones;
use crate::plan::{atender, Orden, Plan};
use crate::{atrapar_senales, panel, pcap, rx, TERMINAR};
use std::io;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// Un beacon inventado (con su FCS): la red `ssid` desde la MAC `mac`, en `canal`, protegida como
/// dice `seguridad` (los mismos nombres que devuelve `Trama::seguridad`).
pub fn beacon(
    mac: &Mac,
    ssid: &str,
    canal: u8,
    seguridad: &str,
    secuencia: u16,
    reloj_us: u64,
) -> Vec<u8> {
    let mut t = vec![0x80, 0x00, 0x00, 0x00]; // beacon, sin banderas, duración 0
    t.extend_from_slice(&[0xff; 6]); // a todos
    t.extend_from_slice(mac); // origen
    t.extend_from_slice(mac); // red (BSSID)
    t.extend_from_slice(&((secuencia & 0x0fff) << 4).to_le_bytes());
    t.extend_from_slice(&reloj_us.to_le_bytes());
    // Cada 100 TU; capacidades: red con AP (bit 0), cifrada (bit 4), ranura corta (bit 10).
    let cifrada = !matches!(seguridad, "abierta" | "owe");
    t.extend_from_slice(&[0x64, 0x00, 0x01 | ((cifrada as u8) << 4), 0x04]);
    t.extend_from_slice(&[0x00, ssid.len() as u8]);
    t.extend_from_slice(ssid.as_bytes());
    t.extend_from_slice(&[0x01, 0x01, 0x82]); // velocidades: 1 Mbit/s (básica)
    t.extend_from_slice(&[0x03, 0x01, canal]); // en qué canal está
    let formas: &[u8] = match seguridad {
        "wpa2" => &[2],
        "wpa3" => &[8],
        "wpa2-wpa3" => &[2, 8],
        "empresa" => &[1],
        "owe" => &[18],
        _ => &[],
    };
    if !formas.is_empty() {
        // RSN: versión 1, grupo CCMP, un cifrado (CCMP) y las formas de autenticar.
        let mut rsn = vec![1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4];
        rsn.extend_from_slice(&[formas.len() as u8, 0]);
        for f in formas {
            rsn.extend_from_slice(&[0x00, 0x0f, 0xac, *f]);
        }
        rsn.extend_from_slice(&[0, 0]); // capacidades
        t.extend_from_slice(&[48, rsn.len() as u8]);
        t.extend_from_slice(&rsn);
    }
    if seguridad == "wpa" {
        t.extend_from_slice(&[221, 6, 0x00, 0x50, 0xf2, 0x01, 1, 0]);
    }
    let fcs = rx::crc32(&t);
    t.extend_from_slice(&fcs.to_le_bytes());
    t
}

/// El beacon de `interfaz-sin-antena`: la red "rtl8188eu-prueba" desde una MAC "administrada
/// localmente" (el 02 del principio: no es de ningún fabricante).
fn beacon_de_prueba(secuencia: u16, canal: u8, reloj_us: u64) -> Vec<u8> {
    let mac = [0x02, 0x00, 0x00, 0x88, 0x18, 0x8e];
    beacon(
        &mac,
        "rtl8188eu-prueba",
        canal,
        "abierta",
        secuencia,
        reloj_us,
    )
}

/// Para probar la interfaz y el socket de control sin la antena (por ejemplo en Docker): cada
/// 100 ms entrega un beacon inventado, anotado con el canal del plan.
pub fn interfaz_sin_antena(op: &Opciones) -> io::Result<()> {
    atrapar_senales();
    let (vivo, control) = armar_interfaz(op)?;
    let mut m = vivo.expect("modo interfaz");
    let mut plan = Plan::nuevo(op.canales.clone(), op.ms_por_canal);
    let empezo = Instant::now();
    let fin = op.segundos.map(|s| empezo + Duration::from_secs(s));
    let mut proximo_salto = empezo + plan.por_canal;
    let mut secuencia: u16 = 0;
    println!(
        "entregando beacons inventados: {} (Ctrl+C para terminar)",
        plan.texto()
    );
    while !TERMINAR.load(Relaxed) && fin.is_none_or(|f| Instant::now() < f) {
        let ahora = Instant::now();
        if plan.salta() && ahora >= proximo_salto {
            plan.avanzar();
            proximo_salto = ahora + plan.por_canal;
        }
        if let Some(ctl) = &control {
            let (entregadas, tirados) = (m.entregadas, m.tirados);
            let mut consulta = |orden: &Orden, p: &Plan| {
                match orden {
                // Inventada pero fija por canal, para probar el camino hasta el panel.
                Orden::Ocupacion => {
                    let v: Vec<String> = (1..=13u32)
                        .map(|c| format!("{c}={}.0", 10 + c * 37 % 60))
                        .collect();
                    format!("ok: {} en 60 s", v.join(" "))
                }
                _ => format!(
                    "en el canal {}; {}; entregadas {entregadas}, pedidos de transmitir tirados {tirados}",
                    p.actual(),
                    p.texto()
                ),
            }
            };
            if atender(ctl, &mut plan, &mut consulta) {
                proximo_salto = Instant::now() + plan.por_canal;
            }
        }
        let reloj = empezo.elapsed().as_micros() as u64;
        let b = beacon_de_prueba(secuencia, plan.actual(), reloj);
        let a = pcap::Anotacion {
            tsf: reloj,
            canal: plan.actual(),
            senal_dbm: Some(-40),
            tasa_500k: Some(2),
            mcs: None,
            cck: true,
            preambulo_corto: false,
            fcs_mal: false,
        };
        m.entregar(&pcap::radiotap(&a), &b);
        m.tirar_lo_que_manden();
        secuencia = secuencia.wrapping_add(1);
        std::thread::sleep(Duration::from_millis(100));
    }
    println!(
        "{}: entregadas {}, sin entregar {}, pedidos de transmitir tirados {}",
        m.nombre, m.entregadas, m.sin_entregar, m.tirados
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// panel --demo: un barrio inventado
// ---------------------------------------------------------------------------------------------

/// (nombre, canal, señal en dBm, seguridad). Ninguna existe.
const BARRIO: [(&str, u8, i32, &str); 11] = [
    ("Lunita", 6, -38, "wpa2-wpa3"),
    ("Taller 4", 11, -47, "wpa2"),
    ("Panadería Sol", 1, -52, "wpa2"),
    ("El Faro", 11, -56, "wpa3"),
    ("Biblioteca", 6, -59, "abierta"),
    ("gato_5000", 11, -63, "wpa2"),
    ("", 6, -66, "wpa2"),
    ("Colegio", 11, -71, "empresa"),
    ("Invitados", 11, -71, "owe"),
    ("Kiosco", 4, -77, "wep"),
    ("abuela wifi", 13, -82, "wpa"),
];

/// Qué parte del tiempo está ocupado cada canal, en %, sin las idas y vueltas.
const CARGA: [f64; 15] = [
    0., 33., 29., 26., 24., 30., 47., 28., 22., 29., 38., 61., 33., 18., 0.,
];

/// Números al azar para la demostración (xorshift): no hace falta que sean buenos.
struct Azar(u64);

impl Azar {
    /// Entre 0 y 1.
    fn numero(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Lo que mandaría la antena por USB para esa trama: el descriptor de 24 bytes, los 32 de estado
/// del PHY y la trama. Va a 6 Mbit/s (OFDM), donde la señal es `potencia / 2 - 110`.
fn transferencia(trama: &[u8], dbm: i32, tsf: u32, danada: bool) -> Vec<u8> {
    let p0 = trama.len() as u32 | ((danada as u32) << 14) | (4 << 16) | (1 << 26);
    let mut b = vec![0u8; 24 + 32];
    b[0..4].copy_from_slice(&p0.to_le_bytes());
    b[12..16].copy_from_slice(&4u32.to_le_bytes()); // velocidad 4 = 6 Mbit/s
    b[20..24].copy_from_slice(&tsf.to_le_bytes());
    b[24 + 4] = ((dbm + 110).clamp(0, 127) * 2) as u8;
    b.extend_from_slice(trama);
    if danada {
        let ultimo = b.len() - 1;
        b[ultimo] ^= 0xff; // un byte cambiado en el aire: el CRC no da
    }
    b
}

/// El panel con un barrio inventado, para verlo sin la antena (y sin ser root). Las tramas se
/// arman como las manda el chip y pasan por el mismo camino que las de verdad.
pub fn panel_demo(op: &Opciones) -> io::Result<()> {
    atrapar_senales();
    let Some(web) = abrir_panel(op)? else {
        return Err(io::Error::other("la demostración es del panel"));
    };
    let datos = panel::Datos::nuevos("demo", "demostración: un barrio inventado".into());
    let mut esc = Escucha::nueva(op, None, Some(datos))?;
    let mut ocup = OcupacionContinua::vacia();
    let mut plan = Plan::nuevo(op.canales.clone(), op.ms_por_canal);
    let mut azar = Azar(0x9e37_79b9_7f4a_7c15);
    let empezo = Instant::now();
    let fin = op.segundos.map(|s| empezo + Duration::from_secs(s));
    let mut proximo_salto = empezo + plan.por_canal;
    let mut beacons = [0u64; BARRIO.len()]; // cuántos mandó cada red
    let mut previa = empezo;
    println!("demostración, sin la antena (Ctrl+C para terminar)");
    while !TERMINAR.load(Relaxed) && fin.is_none_or(|f| Instant::now() < f) {
        let ahora = Instant::now();
        let t = empezo.elapsed();
        let mut cambio = false;
        while let Some(orden) = web.pedido() {
            cambio |= plan.aplicar(orden);
        }
        // El canal está más y menos ocupado con el tiempo, cada uno a su ritmo.
        let carga = |canal: u8| {
            let (c, s) = (canal as f64, t.as_secs_f64());
            CARGA[canal as usize] * (1.0 + 0.18 * (s / (17.0 + c) + c).sin())
        };
        if cambio || ahora >= proximo_salto {
            let medido = plan.actual();
            let ruido = 10.0 * (azar.numero() - 0.5);
            let ocupado = (carga(medido) + ruido).clamp(0.0, 100.0);
            ocup.anotar(medido, (ocupado * 10.0) as u64, 1000);
            if !cambio {
                plan.avanzar();
            }
            esc.est.saltos += (plan.actual() != medido) as u64;
            proximo_salto = ahora + plan.por_canal;
        }
        let canal = plan.actual();
        let tsf = t.as_micros() as u64;
        let mut llegaron = Vec::new();
        for (i, (ssid, suyo, dbm, seguridad)) in BARRIO.iter().enumerate() {
            let deberia = tsf / 102_400 + 1; // un beacon cada 102,4 ms
            let lejos = canal.abs_diff(*suyo);
            if beacons[i] < deberia && lejos <= 1 {
                let mac = [0x02, 0x00, 0x5e, 0x00, 0x00, i as u8 + 1];
                let b = beacon(&mac, ssid, *suyo, seguridad, deberia as u16, tsf);
                let varia = (6.0 * (azar.numero() - 0.5)) as i32;
                llegaron.push((b, dbm + varia - 14 * lejos as i32));
            }
            beacons[i] = deberia;
        }
        // El resto del tráfico: reconocimientos (ACK) y datos, más cuanto más ocupado el canal.
        let cuantas = carga(canal) * 4.0 * ahora.duration_since(previa).as_secs_f64();
        for _ in 0..(cuantas + azar.numero()) as usize {
            let mut b = if azar.numero() < 0.7 {
                vec![0xd4, 0x00, 0x00, 0x00, 0x02, 0x00, 0x5e, 0x00, 0x00, 0x77]
            } else {
                let mut b = vec![0x88, 0x42, 0x30, 0x00];
                b.extend_from_slice(&[0x02, 0x00, 0x5e, 0x00, 0x00, 0x77]);
                b.extend_from_slice(&[0x02, 0x00, 0x5e, 0x00, 0x00, 0x01].repeat(2));
                b.extend_from_slice(&[0u8; 84]);
                b
            };
            b.extend_from_slice(&rx::crc32(&b).to_le_bytes());
            llegaron.push((b, -50 - (30.0 * azar.numero()) as i32));
        }
        previa = ahora;
        for (trama, dbm) in llegaron {
            let danada = azar.numero() < 0.07;
            let usb = transferencia(&trama, dbm, tsf as u32, danada);
            esc.est.transferencias += 1;
            rx::desarmar(&usb, |p| esc.procesar(p, canal, false));
        }
        if esc.panel.as_ref().is_some_and(|d| d.toca(ahora)) {
            panel::actualizar(&web, &mut esc, &plan, canal, &ocup.recientes(), ahora);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    println!("\n{}", esc.resumen(empezo.elapsed().as_secs_f64()));
    Ok(())
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::ieee80211::Trama;

    #[test]
    fn la_transferencia_inventada_se_lee_como_una_real() {
        let b = beacon(&[0x02, 0, 0, 0, 0, 1], "Lunita", 6, "wpa3", 7, 1);
        for (dbm, danada) in [(-38, false), (-82, true)] {
            let usb = transferencia(&b, dbm, 123, danada);
            let mut vistas = 0;
            let r = rx::desarmar(&usb, |p| {
                let phy = rx::EstadoPhy::desarmar(p.phy.unwrap()).unwrap();
                assert_eq!(rx::senal(&p.d, &phy), dbm);
                assert!(rx::senal_confiable(&p.d, &phy));
                assert_eq!((p.d.tsf, p.d.crc_malo), (123, danada));
                assert_eq!(rx::fcs_bien(p.datos), !danada);
                vistas += 1;
            });
            assert!(vistas == 1 && !r.roto && r.sobrantes == 0);
        }
    }

    #[test]
    fn el_beacon_inventado_se_lee() {
        let b = beacon_de_prueba(4097, 6, 123_456);
        assert!(rx::fcs_bien(&b));
        let t = Trama::desarmar(&b[..b.len() - 4]).unwrap();
        assert!(t.es_beacon_o_respuesta());
        assert_eq!(t.ssid().as_deref(), Some("rtl8188eu-prueba"));
        assert_eq!(t.canal_anunciado(), Some(6));
        assert_eq!(t.secuencia, Some(1), "la secuencia es de 12 bits");
    }
}
