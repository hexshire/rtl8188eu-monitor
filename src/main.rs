// SPDX-License-Identifier: GPL-2.0-only
//! rtl8188eu: driver en espacio de usuario para la antena WiFi USB TP-Link TL-WN722N v2/v3
//! (Realtek RTL8188EUS), sólo para escuchar en modo monitor. Nunca transmite.
//!
//! Los comandos están en `USO`, más abajo. Todo lo que toca la antena necesita root (sudo).
//! Cómo funciona el chip, paso por paso: docs/NOTAS.md.

mod chip;
mod comandos;
mod demo;
mod efuse;
mod escucha;
mod firmware;
mod ieee80211;
mod medidores;
mod monitor;
mod opciones;
mod panel;
mod pcap;
mod plan;
mod red;
mod redes;
// Hay registros y bits documentados que todavía no se usan.
#[allow(dead_code)]
mod registros;
mod rx;
mod senal;
#[allow(dead_code)]
mod sys;
mod tablas;
#[allow(dead_code)]
mod usb;

use comandos::{info, medidores_cmd, orden};
use demo::{interfaz_sin_antena, panel_demo};
use escucha::escuchar;
use opciones::{Modo, Opciones};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Se pone en true con Ctrl+C (SIGINT), SIGTERM o SIGHUP.
pub static TERMINAR: AtomicBool = AtomicBool::new(false);

extern "C" fn al_recibir_senal(_: i32) {
    // En un manejador de señales sólo se pueden hacer cosas mínimas: guardar un bool.
    TERMINAR.store(true, Relaxed);
}

pub fn atrapar_senales() {
    unsafe {
        sys::signal(sys::SIGINT, al_recibir_senal as usize);
        sys::signal(sys::SIGTERM, al_recibir_senal as usize);
        // Si se corta el SSH llega SIGHUP: también terminar bien (devolviendo la antena).
        sys::signal(sys::SIGHUP, al_recibir_senal as usize);
    }
}

const USO: &str = "\
uso:
  rtl8188eu panel [canales] [segundos] [--ms N] [--puerto N] [--pcap ARCHIVO] [--demo]
      el panel web, en http://127.0.0.1:8188; con --demo, sin la antena y en cualquier sistema
  rtl8188eu escuchar [canales] [segundos] [--ms N] [--pcap ARCHIVO] [--resumen] [--crudo]
      muestra cada trama que se oye; con varios canales, salta
  rtl8188eu interfaz [canales] [segundos] [--ms N] [--nombre rtlmon0] [--control RUTA]
                     [--sin-tramas S] [--pcap ARCHIVO] [--panel PUERTO]
      crea la interfaz de red rtlmon0 en modo monitor, para tcpdump, Wireshark, etc.
  rtl8188eu orden [--control RUTA] canal N | canales LISTA | ms N | estado | ocupacion
      le manda una orden a la interfaz que está corriendo
  rtl8188eu interfaz-sin-antena [canales] [segundos] [--ms N] [--nombre ...] [--control ...]
      la misma interfaz con beacons inventados
  rtl8188eu info | descriptores
      qué chip es y qué dice su memoria de fábrica | la configuración USB
  rtl8188eu senal [canal] [segundos]
      compara las señales bien y mal leídas de cada transmisor
  rtl8188eu medidores [canales] [--pasadas N] [--40]
      ruido, ocupación y espectro según los medidores del chip

canales: 11, 1,6,11, 1-13 o todos (se pueden repetir). Con la antena hace falta ser root.
Otra antena con el mismo chip (sin probar): RTL8188EU_ID=vvvv:pppp";

const USO_EN: &str = "\
usage:
  rtl8188eu panel [channels] [seconds] [--ms N] [--puerto PORT] [--pcap FILE] [--demo]
      the web panel, at http://127.0.0.1:8188; --demo needs no adapter and runs on any system
  rtl8188eu escuchar [channels] [seconds] [--ms N] [--pcap FILE] [--resumen] [--crudo]
      listen: prints every frame it hears; hops if you give it several channels
      (--resumen: only a summary every 10 s; --crudo: raw descriptors too)
  rtl8188eu interfaz [channels] [seconds] [--ms N] [--nombre rtlmon0] [--control PATH]
                     [--sin-tramas S] [--pcap FILE] [--panel PORT]
      creates the monitor-mode network interface rtlmon0, for tcpdump, Wireshark, etc.
      (--sin-tramas: exit with an error after S seconds without a frame; 0 = never)
  rtl8188eu orden [--control PATH] canal N | canales LIST | ms N | estado | ocupacion
      sends an order to the running interface: one channel, several channels, time on each,
      status, how busy each channel is
  rtl8188eu interfaz-sin-antena [channels] [seconds] [--ms N] [--nombre ...] [--control ...]
      the same interface with made-up beacons
  rtl8188eu info | descriptores
      which chip it is and what its factory memory says | the USB configuration
  rtl8188eu senal [channel] [seconds]
      compares good and bad signal readings for each transmitter
  rtl8188eu medidores [channels] [--pasadas N] [--40]
      noise, busy time and spectrum from the chip's own meters

channels: 11, 1,6,11, 1-13 or todos (all); they can repeat. --ms: time on each channel.
Anything that uses the adapter needs root. Messages are in Spanish.
Another adapter with the same chip (untested): RTL8188EU_ID=vvvv:pppp";

/// La ayuda, en castellano si el sistema está en castellano; si no, en inglés.
fn uso() -> &'static str {
    let idioma = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    match idioma.starts_with("es") {
        true => USO,
        false => USO_EN,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let demo = args.first().is_some_and(|a| a == "panel") && args.iter().any(|a| a == "--demo");
    if !cfg!(target_os = "linux") && !demo {
        eprintln!(
            "{}\n\ncon la antena sólo anda en Linux; acá podés ver el panel sin ella: rtl8188eu panel --demo\n\
             with the adapter it only runs on Linux; here you can see the panel without it: rtl8188eu panel --demo",
            uso()
        );
        std::process::exit(1);
    }
    let r = match args.first().map(String::as_str) {
        Some("panel") => Opciones::leer(&args[1..], Modo::Panel).and_then(|o| match o.demo {
            true => panel_demo(&o),
            false => escuchar(&o),
        }),
        Some("descriptores") => chip::mostrar_descriptores(),
        Some("info") => info(),
        Some("escuchar") => Opciones::leer(&args[1..], Modo::Lista).and_then(|o| escuchar(&o)),
        Some("senal") => Opciones::leer(&args[1..], Modo::Senal).and_then(|o| escuchar(&o)),
        Some("interfaz") => Opciones::leer(&args[1..], Modo::Interfaz).and_then(|o| escuchar(&o)),
        Some("orden") => orden(&args[1..]),
        Some("medidores") => medidores_cmd(&args[1..]),
        Some("interfaz-sin-antena") => {
            Opciones::leer(&args[1..], Modo::Interfaz).and_then(|o| interfaz_sin_antena(&o))
        }
        _ => {
            eprintln!("{}", uso());
            std::process::exit(2);
        }
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
