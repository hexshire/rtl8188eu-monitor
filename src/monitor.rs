// SPDX-License-Identifier: GPL-2.0-only
//! La antena como interfaz de red en modo monitor (`rtlmon0`): cualquier programa la puede usar
//! como si fuera una placa WiFi del kernel en modo monitor (tcpdump, Wireshark, Kismet...).
//!
//! Es una interfaz TUN: una placa de red de mentira que crea el kernel y que del otro lado maneja
//! este programa, por el archivo /dev/net/tun. Lo que escribimos ahí, el kernel lo ve como
//! "recibido por rtlmon0" y se lo da a todos los que escuchan esa interfaz. Cada trama va con su
//! encabezado radiotap adelante (el mismo del .pcap), y con TUNSETLINK le decimos al kernel que
//! el enlace es "802.11 + radiotap" (tipo 803, el de las interfaces de monitor de mac80211): así
//! libpcap sabe leerlas.
//!
//! Es sólo de ida. Lo que el sistema intente mandar por rtlmon0 nos llega como lecturas de
//! /dev/net/tun y se tira (se cuenta): este driver no tiene con qué transmitir.
//!
//! Además hay un socket de control: un socket Unix de datagramas (`/run/rtl8188eu.sock`) por
//! donde otro programa manda una orden de texto ("canal 6", "canales 1-13", "ms 200", "estado")
//! y recibe la respuesta. Es lo que con una placa del kernel se hace con `iw dev ... set channel`.

use crate::red::levantar;
use crate::sys::{self, *};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::raw::c_ulong;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::PathBuf;

/// "Entrada/salida": lo que devuelve `write` en una interfaz TUN que está abajo.
const EIO: i32 = 5;

pub struct Monitor {
    archivo: File,
    pub nombre: String,
    /// Para armar cada paquete sin pedir memoria cada vez.
    paquete: Vec<u8>,
    /// Tramas que el kernel aceptó.
    pub entregadas: u64,
    /// Tramas que el kernel no aceptó (por ejemplo, porque alguien bajó la interfaz).
    pub sin_entregar: u64,
    /// Paquetes que el sistema quiso mandar por la interfaz: se tiran.
    pub tirados: u64,
    /// El último error al entregar, para avisar una vez y no en cada trama.
    ultimo_error: Option<i32>,
}

impl Monitor {
    /// Crea la interfaz `nombre`, le pone el tipo "802.11 + radiotap" y la levanta.
    pub fn crear(nombre: &str) -> io::Result<Monitor> {
        let archivo = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(O_NONBLOCK)
            .open("/dev/net/tun")
            .map_err(|e| io::Error::new(e.kind(), format!("no pude abrir /dev/net/tun: {e}")))?;
        let fd = archivo.as_raw_fd();
        let mut pedido = IfReq::con_nombre(nombre)?;
        // TUN y no TAP: con TAP el kernel leería los primeros 14 bytes como un encabezado
        // Ethernet (y ahí está el radiotap). Y sin IFF_NO_PI: cada paquete lleva 4 bytes
        // adelante (struct tun_pi) donde le decimos de qué protocolo es.
        pedido.poner_banderas(IFF_TUN);
        chequear(unsafe { sys::ioctl(fd, TUNSETIFF, &mut pedido) }).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "no pude crear la interfaz {nombre} ({e}): ¿hay otro rtl8188eu corriendo, \
                     u otra interfaz con ese nombre?"
                ),
            )
        })?;
        let nombre = pedido.nombre();
        // El tipo se cambia con la interfaz abajo (recién creada lo está). El valor va directo.
        chequear(unsafe { sys::ioctl(fd, TUNSETLINK, ARPHRD_IEEE80211_RADIOTAP as c_ulong) })
            .map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("no pude ponerle a {nombre} el tipo radiotap: {e}"),
                )
            })?;
        // No es una interfaz para IP: que el kernel no le arme IPv6 (así no intenta mandar
        // nada por ella). Si IPv6 no está, el archivo no existe y no importa.
        let _ = std::fs::write(
            format!("/proc/sys/net/ipv6/conf/{nombre}/disable_ipv6"),
            "1",
        );
        levantar(&nombre, true)
            .map_err(|e| io::Error::new(e.kind(), format!("no pude levantar {nombre}: {e}")))?;
        Ok(Monitor {
            archivo,
            nombre,
            paquete: Vec::with_capacity(4096),
            entregadas: 0,
            sin_entregar: 0,
            tirados: 0,
            ultimo_error: None,
        })
    }

    /// Entrega al kernel una trama (con el FCS al final) con su encabezado radiotap adelante.
    pub fn entregar(&mut self, radiotap: &[u8], trama: &[u8]) {
        self.paquete.clear();
        // struct tun_pi: banderas (2 bytes, ninguna) y el protocolo (2 bytes, big endian).
        self.paquete.extend_from_slice(&[0, 0]);
        self.paquete.extend_from_slice(&ETH_P_ALL.to_be_bytes());
        self.paquete.extend_from_slice(radiotap);
        self.paquete.extend_from_slice(trama);
        // En TUN cada `write` es un paquete entero: entra todo o nada. (Por eso no `write_all`,
        // que mandaría el resto como otro paquete.)
        let r = match (&self.archivo).write(&self.paquete) {
            Ok(n) if n == self.paquete.len() => Ok(()),
            Ok(n) => Err(io::Error::other(format!(
                "entró a medias ({n} de {} bytes)",
                self.paquete.len()
            ))),
            Err(e) => Err(e),
        };
        match r {
            Ok(()) => {
                self.entregadas += 1;
                if self.ultimo_error.take().is_some() {
                    println!("{}: vuelve a entregar tramas", self.nombre);
                }
            }
            Err(e) => {
                self.sin_entregar += 1;
                let errno = e.raw_os_error().unwrap_or(0);
                if self.ultimo_error != Some(errno) {
                    self.ultimo_error = Some(errno);
                    if errno == EIO {
                        println!(
                            "{0}: la bajaron, no se entregan tramas (se levanta con `ip link set {0} up`)",
                            self.nombre
                        );
                    } else {
                        println!("{}: no pude entregar una trama: {e}", self.nombre);
                    }
                }
            }
        }
    }

    /// Lee y tira lo que el sistema quiso mandar por la interfaz.
    pub fn tirar_lo_que_manden(&mut self) {
        let mut buf = [0u8; 4096];
        // El archivo no bloquea: cuando no hay más, `read` da error (EAGAIN) y se termina.
        while let Ok(n) = (&self.archivo).read(&mut buf) {
            if n == 0 {
                break;
            }
            self.tirados += 1;
        }
    }
}

/// El socket de control: órdenes de texto, una por datagrama.
pub struct Control {
    sock: UnixDatagram,
    pub ruta: PathBuf,
}

impl Control {
    pub fn abrir(ruta: &str) -> io::Result<Control> {
        let ruta = PathBuf::from(ruta);
        // Si quedó uno de una vez anterior que no pudo borrarlo, se borra. Si hubiera otro
        // rtl8188eu corriendo no se llegaría hasta acá: la antena estaría ocupada.
        if std::fs::symlink_metadata(&ruta).is_ok_and(|m| m.file_type().is_socket()) {
            let _ = std::fs::remove_file(&ruta);
        }
        let sock = UnixDatagram::bind(&ruta).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("no pude crear el socket de control {}: {e}", ruta.display()),
            )
        })?;
        // Para mandarle una orden hace falta poder escribir el archivo: sólo root.
        std::fs::set_permissions(&ruta, std::fs::Permissions::from_mode(0o600))?;
        sock.set_nonblocking(true)?;
        Ok(Control { sock, ruta })
    }

    /// La próxima orden que haya llegado, si hay, y quién la mandó.
    pub fn recibir(&self) -> Option<(String, SocketAddr)> {
        let mut buf = [0u8; 512];
        let (n, de) = self.sock.recv_from(&mut buf).ok()?;
        Some((String::from_utf8_lossy(&buf[..n]).trim().to_string(), de))
    }

    /// Contesta, si el que mandó la orden tiene dirección (si no, no hay a dónde).
    pub fn responder(&self, texto: &str, a: &SocketAddr) {
        if !a.is_unnamed() {
            let _ = self.sock.send_to_addr(texto.as_bytes(), a);
        }
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.ruta);
    }
}
