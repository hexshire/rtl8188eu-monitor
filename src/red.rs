// SPDX-License-Identifier: GPL-2.0-only
//! Subir y bajar interfaces de red, y dejar quieta la que el kernel le hizo a la antena (`wlx...`)
//! antes de sacársela a rtl8xxxu.
//!
//! Lo segundo no es cortesía. rtl8xxxu tiene dos errores que aparecen si se le saca la antena
//! mientras recibe o mientras alguien está levantando su interfaz (NetworkManager lo hace apenas
//! aparece): le quedan tareas pendientes que siguen corriendo sobre memoria que ya devolvió, y eso
//! puede arruinar cualquier otra cosa del kernel. Se arreglaron recién en Linux 7.3 y 7.4
//! (docs/NOTAS.md §1). Con la interfaz abajo, rtl8xxxu ya paró todo antes de que le saquemos nada.

use crate::sys::{self, *};
use crate::usb::interfaces_de_red;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::sleep;
use std::time::{Duration, Instant};

/// Cuánto se insiste. Una interfaz recién aparecida cambia de nombre (`wlan0` → `wlx...`) y
/// NetworkManager tarda en conocerla, pero todo eso pasa en menos de un segundo.
const PACIENCIA: Duration = Duration::from_secs(4);
/// Con la interfaz ya abajo, lo que rtl8xxxu tuviera encolado termina en unos milisegundos.
const REPOSO: Duration = Duration::from_millis(150);

/// Equivale a `ip link set <nombre> up` (o `down`). Los ioctl de interfaces se hacen sobre un
/// socket cualquiera: uno Unix, que no es de red (así anda también adentro de un servicio de
/// systemd que no deja usar sockets de red). Al bajarla, no vuelve hasta que el driver paró.
pub fn levantar(nombre: &str, arriba: bool) -> io::Result<()> {
    let (s, mut pedido) = banderas(nombre)?;
    let nuevas = match arriba {
        true => pedido.banderas() | IFF_UP,
        false => pedido.banderas() & !IFF_UP,
    };
    if nuevas == pedido.banderas() {
        return Ok(());
    }
    pedido.poner_banderas(nuevas);
    chequear(unsafe { sys::ioctl(s.as_raw_fd(), SIOCSIFFLAGS, &mut pedido) }).map(|_| ())
}

fn banderas(nombre: &str) -> io::Result<(OwnedFd, IfReq)> {
    let s = unsafe { OwnedFd::from_raw_fd(chequear(sys::socket(AF_UNIX, SOCK_DGRAM, 0))?) };
    let mut pedido = IfReq::con_nombre(nombre)?;
    chequear(unsafe { sys::ioctl(s.as_raw_fd(), SIOCGIFFLAGS, &mut pedido) })?;
    Ok((s, pedido))
}

fn esta_abajo(nombre: &str) -> bool {
    banderas(nombre).is_ok_and(|(_, p)| p.banderas() & IFF_UP == 0)
}

/// Le pide a NetworkManager que deje de manejar la interfaz, para que no la vuelva a levantar
/// justo cuando se la sacamos al kernel. Al devolver la antena aparece una interfaz nueva, y ésa
/// la vuelve a manejar como siempre. Devuelve false si NetworkManager todavía no la conoce.
fn que_networkmanager_la_suelte(nombre: &str) -> bool {
    // 10 = "no existe esa interfaz". Sin nmcli, o con NetworkManager apagado (8), no hay nada que
    // pedirle.
    nmcli_managed(nombre, "no") != Some(10)
}

fn nmcli_managed(nombre: &str, valor: &str) -> Option<i32> {
    Command::new("nmcli")
        .args(["--wait", "3", "device", "set", nombre, "managed", valor])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code())
}

/// Deshace `aquietar`, si al final no se le pudo sacar la antena al kernel.
pub fn volver_a_levantar(carpeta: &Path) {
    for r in interfaces_de_red(carpeta) {
        let _ = nmcli_managed(&r, "yes");
        let _ = levantar(&r, true);
    }
}

/// Deja abajo, y sin nadie que las levante, las interfaces de red que el kernel le hizo a la
/// interfaz USB `carpeta`.
pub fn aquietar(carpeta: &Path) -> io::Result<()> {
    aquietar_con(carpeta, PACIENCIA, &mut que_networkmanager_la_suelte)
}

fn aquietar_con(
    carpeta: &Path,
    paciencia: Duration,
    soltar: &mut dyn FnMut(&str) -> bool,
) -> io::Result<()> {
    let fin = Instant::now() + paciencia;
    loop {
        // Se vuelve a leer en cada vuelta: puede estar cambiando de nombre.
        let redes = interfaces_de_red(carpeta);
        let mut sueltas = true;
        for r in &redes {
            sueltas &= soltar(r);
            let _ = levantar(r, false); // si falló, se ve abajo
        }
        if redes.is_empty() {
            return Ok(());
        }
        sleep(REPOSO);
        let abajo = redes.iter().all(|r| esta_abajo(r));
        let se_acabo = Instant::now() >= fin;
        match (abajo, sueltas || se_acabo) {
            (true, true) => return Ok(()),
            _ if se_acabo => {
                return Err(io::Error::other(format!(
                "no pude dejar abajo {}: algo la vuelve a levantar. Sacarle la antena al kernel \
                     así es peligroso (docs/NOTAS.md §1); pará lo que la esté usando",
                redes.join(", ")
            )))
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use crate::monitor::Monitor;

    /// Una "interfaz USB" de mentira: una carpeta con `net/<nombre>` adentro, como en sysfs.
    fn carpeta_con(nombre: &str) -> std::path::PathBuf {
        let c = std::env::temp_dir().join(format!("rtl8188eu-prueba-{nombre}"));
        std::fs::create_dir_all(c.join("net").join(nombre)).unwrap();
        c
    }

    #[test]
    fn sin_interfaz_de_red_no_hay_nada_que_hacer() {
        let vacia = std::env::temp_dir().join("rtl8188eu-prueba-no-existe");
        let mut pedidos = 0;
        let r = aquietar_con(&vacia, Duration::ZERO, &mut |_| {
            pedidos += 1;
            true
        });
        assert!(r.is_ok() && pedidos == 0);
    }

    #[test]
    #[ignore = "necesita Linux, root y /dev/net/tun"]
    fn la_baja_y_espera_a_networkmanager() {
        let m = Monitor::crear("rtlquieta0").unwrap(); // la crea y la levanta
        let c = carpeta_con(&m.nombre);
        assert!(!esta_abajo(&m.nombre));
        // NetworkManager la conoce recién al tercer pedido: hay que insistir.
        let mut pedidos = 0;
        let s = Duration::from_secs(3);
        aquietar_con(&c, s, &mut |_| {
            pedidos += 1;
            pedidos >= 3
        })
        .unwrap();
        assert!(esta_abajo(&m.nombre) && pedidos == 3);
        // Si no la conoce nunca pero la interfaz está abajo, se sigue.
        let inicio = Instant::now();
        aquietar_con(&c, Duration::from_millis(500), &mut |_| false).unwrap();
        assert!(inicio.elapsed() < Duration::from_secs(1));
        // Si alguien la levanta todo el tiempo, se avisa en vez de seguir.
        let n = m.nombre.clone();
        let seguir = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let copia = seguir.clone();
        let hilo = std::thread::spawn(move || {
            while copia.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = levantar(&n, true);
                sleep(Duration::from_millis(5));
            }
        });
        let r = aquietar_con(&c, Duration::from_millis(500), &mut |_| true);
        seguir.store(false, std::sync::atomic::Ordering::Relaxed);
        hilo.join().unwrap();
        assert!(r.unwrap_err().to_string().contains("rtlquieta0"));
        // Con la de verdad (sin nmcli instalado no hay a quién pedirle).
        levantar(&m.nombre, true).unwrap();
        aquietar(&c).unwrap();
        assert!(esta_abajo(&m.nombre));
        volver_a_levantar(&c);
        assert!(!esta_abajo(&m.nombre));
        std::fs::remove_dir_all(c).unwrap();
    }
}
