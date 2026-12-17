// SPDX-License-Identifier: GPL-2.0-only
//! Llamadas al sistema de Linux hechas a mano, sin el crate `libc`.
//!
//! Rust ya enlaza contra la biblioteca de C del sistema (glibc, o musl si se compila estático),
//! así que alcanza con declarar las funciones que queremos (`ioctl`, `poll`, `signal`) y copiar
//! las estructuras del kernel con `#[repr(C)]` para que queden igual en memoria. Las estructuras
//! salen de `include/uapi/linux/usbdevice_fs.h` e `include/uapi/linux/if_tun.h`.

use std::ffi::c_void;
use std::io;
use std::os::raw::{c_int, c_short, c_ulong};

extern "C" {
    pub fn ioctl(fd: c_int, pedido: c_ulong, ...) -> c_int;
    pub fn poll(fds: *mut PollFd, cantidad: c_ulong, espera_ms: c_int) -> c_int;
    pub fn signal(senal: c_int, manejador: extern "C" fn(c_int)) -> usize;
    pub fn socket(familia: c_int, tipo: c_int, protocolo: c_int) -> c_int;
}

/// Convierte el "-1 y errno" de C en un `io::Result` de Rust.
pub fn chequear(ret: c_int) -> io::Result<c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

// ---------------------------------------------------------------------------------------------
// Números de ioctl. En Linux un número de ioctl empaqueta 4 cosas en 32 bits:
//   bits 30-31: dirección (nada, escribir al kernel, leer del kernel, las dos)
//   bits 16-29: tamaño de la estructura que se pasa
//   bits  8-15: "tipo", una letra por subsistema ('U' = usbfs)
//   bits  0-7 : número de comando
// Son las macros _IO, _IOR, _IOW, _IOWR de C.
// ---------------------------------------------------------------------------------------------

const NADA: u32 = 0;
const ESCRIBE: u32 = 1;
const LEE: u32 = 2;

const fn ioc(dir: u32, tipo: u8, nr: u8, tam: usize) -> c_ulong {
    ((dir << 30) | ((tam as u32) << 16) | ((tipo as u32) << 8) | nr as u32) as c_ulong
}
const fn io(tipo: u8, nr: u8) -> c_ulong {
    ioc(NADA, tipo, nr, 0)
}
const fn ior<T>(tipo: u8, nr: u8) -> c_ulong {
    ioc(LEE, tipo, nr, std::mem::size_of::<T>())
}
const fn iow<T>(tipo: u8, nr: u8) -> c_ulong {
    ioc(ESCRIBE, tipo, nr, std::mem::size_of::<T>())
}
const fn iowr<T>(tipo: u8, nr: u8) -> c_ulong {
    ioc(LEE | ESCRIBE, tipo, nr, std::mem::size_of::<T>())
}

// ---------------------------------------------------------------------------------------------
// usbfs: /dev/bus/usb/BBB/DDD
// ---------------------------------------------------------------------------------------------

/// `struct usbdevfs_ctrltransfer`: un control transfer completo, setup packet + datos.
#[repr(C)]
pub struct UsbControl {
    pub tipo_pedido: u8, // bmRequestType
    pub pedido: u8,      // bRequest
    pub valor: u16,      // wValue
    pub indice: u16,     // wIndex
    pub largo: u16,      // wLength
    pub espera_ms: u32,
    pub datos: *mut c_void,
}

/// `struct usbdevfs_ioctl`: para mandarle un ioctl al driver de una interfaz (por ejemplo,
/// "desconectate" o "volvé a conectarte").
#[repr(C)]
pub struct UsbIoctl {
    pub interfaz: c_int,
    pub codigo: c_int,
    pub datos: *mut c_void,
}

/// `struct usbdevfs_disconnect_claim`: sacarle la interfaz al driver del kernel y quedársela,
/// en un solo paso (para que ningún otro driver se meta en el medio).
#[repr(C)]
pub struct UsbDesconectarYReclamar {
    pub interfaz: u32,
    pub banderas: u32,
    pub driver: [u8; 256],
}
/// "Desconectá a cualquier driver salvo al que se llame como `driver`".
pub const DESCONECTAR_SALVO_DRIVER: u32 = 0x02;

/// `struct usbdevfs_urb`: un pedido de transferencia ASÍNCRONO. Se lo entrega al kernel con
/// SUBMITURB y el programa sigue; cuando la placa contesta, el pedido queda "terminado" y se lo
/// recupera con REAPURB ("cosechar"). Así puede haber varios pedidos esperando a la vez: mientras
/// el programa procesa una trama, la placa ya tiene dónde poner la siguiente.
#[repr(C)]
pub struct UsbUrb {
    pub tipo: u8,     // 3 = bulk
    pub endpoint: u8, // con el bit 7 prendido si es de entrada
    pub estado: i32,  // al cosecharlo: 0 o un errno negativo
    pub banderas: u32,
    pub buffer: *mut c_void,
    pub largo_buffer: i32,
    pub largo_real: i32, // cuántos bytes llegaron
    pub cuadro_inicial: i32,
    pub paquetes_iso: i32,
    pub errores: i32,
    pub senal: u32,
    pub contexto: *mut c_void, // nuestro: lo usamos para saber qué pedido volvió
}
pub const URB_TIPO_BULK: u8 = 3;

pub const USBDEVFS_CONTROL: c_ulong = iowr::<UsbControl>(b'U', 0);
pub const USBDEVFS_SUBMITURB: c_ulong = ior::<UsbUrb>(b'U', 10);
pub const USBDEVFS_DISCARDURB: c_ulong = io(b'U', 11);
pub const USBDEVFS_REAPURBNDELAY: c_ulong = iow::<*mut c_void>(b'U', 13);
pub const USBDEVFS_CLAIMINTERFACE: c_ulong = ior::<u32>(b'U', 15);
pub const USBDEVFS_RELEASEINTERFACE: c_ulong = ior::<u32>(b'U', 16);
pub const USBDEVFS_IOCTL: c_ulong = iowr::<UsbIoctl>(b'U', 18);
pub const USBDEVFS_RESET: c_ulong = io(b'U', 20);
pub const USBDEVFS_CLEAR_HALT: c_ulong = ior::<u32>(b'U', 21);
pub const USBDEVFS_DISCONNECT: c_ulong = io(b'U', 22);
pub const USBDEVFS_CONNECT: c_ulong = io(b'U', 23);
pub const USBDEVFS_DISCONNECT_CLAIM: c_ulong = ior::<UsbDesconectarYReclamar>(b'U', 27);

// Errores que puede traer un pedido cosechado (errno, en negativo en `estado`).
pub const ENOENT: i32 = 2; // el pedido se canceló (DISCARDURB)
pub const EBUSY: i32 = 16; // ocupado (por ejemplo, la interfaz ya tiene driver)
pub const ENODEV: i32 = 19; // la placa ya no está
pub const EPIPE: i32 = 32; // el endpoint se trabó ("stall")
pub const ETIME: i32 = 62;
pub const ENODATA: i32 = 61;
pub const EPROTO: i32 = 71; // errores del bus: se reintenta
pub const EOVERFLOW: i32 = 75; // llegó más de lo que entraba en el buffer
pub const EILSEQ: i32 = 84;
pub const ECONNRESET: i32 = 104;
pub const ESHUTDOWN: i32 = 108;
pub const EAGAIN: i32 = 11;
pub const ENOTTY: i32 = 25;

// ---------------------------------------------------------------------------------------------
// Interfaces de red: /dev/net/tun y los ioctl de sockets
// ---------------------------------------------------------------------------------------------

/// `struct ifreq`: 16 bytes de nombre + una unión de 24 bytes (en 64 bits) que según el
/// pedido es flags, una dirección, el MTU, etc.
#[repr(C)]
pub struct IfReq {
    pub nombre: [u8; 16],
    pub union: [u8; 24],
}

impl IfReq {
    pub fn con_nombre(nombre: &str) -> io::Result<IfReq> {
        let b = nombre.as_bytes();
        if b.is_empty() || b.len() > 15 || b.contains(&b'/') || b.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "nombre de interfaz de 1 a 15 letras, sin barras",
            ));
        }
        let mut r = IfReq {
            nombre: [0; 16],
            union: [0; 24],
        };
        r.nombre[..b.len()].copy_from_slice(b);
        Ok(r)
    }
    pub fn nombre(&self) -> String {
        let fin = self.nombre.iter().position(|&c| c == 0).unwrap_or(16);
        String::from_utf8_lossy(&self.nombre[..fin]).into_owned()
    }
    pub fn banderas(&self) -> c_short {
        c_short::from_ne_bytes([self.union[0], self.union[1]])
    }
    pub fn poner_banderas(&mut self, b: c_short) {
        self.union[..2].copy_from_slice(&b.to_ne_bytes());
    }
}

pub const IFF_UP: c_short = 0x0001;
/// Para TUNSETIFF: interfaz TUN (paquetes sin encabezado Ethernet). La otra es IFF_TAP.
pub const IFF_TUN: c_short = 0x0001;

pub const TUNSETIFF: c_ulong = iow::<c_int>(b'T', 202);
/// Cambia el "tipo de enlace" de la interfaz (dev->type). OJO: el valor va directo en el
/// argumento del ioctl, no un puntero (tun.c hace `tun->dev->type = (int) arg`).
pub const TUNSETLINK: c_ulong = iow::<c_int>(b'T', 205);

pub const SIOCGIFFLAGS: c_ulong = 0x8913;
pub const SIOCSIFFLAGS: c_ulong = 0x8914;
/// `include/uapi/linux/if_arp.h`: "IEEE 802.11 + radiotap header", el tipo de las interfaces
/// de monitor del kernel. Con éste, libpcap sabe que cada paquete empieza con radiotap.
pub const ARPHRD_IEEE80211_RADIOTAP: u16 = 803;
/// `include/uapi/linux/if_ether.h`: "todos los protocolos". Ningún protocolo del kernel puede
/// registrarse para recibir con este número (los que piden ETH_P_ALL van a otra lista, la de
/// los que escuchan todo, como tcpdump), así que nadie intenta interpretar las tramas.
pub const ETH_P_ALL: u16 = 0x0003;

/// Familia de sockets "Unix" (locales). Sirve para los ioctl de interfaces igual que AF_INET: el
/// kernel le pasa a la interfaz los pedidos que el socket no conoce (`sock_do_ioctl`), y un
/// servicio encerrado con `RestrictAddressFamilies=AF_UNIX ...` lo puede usar.
pub const AF_UNIX: c_int = 1;
pub const SOCK_DGRAM: c_int = 2;
/// Para abrir /dev/net/tun sin que `read` se quede esperando.
pub const O_NONBLOCK: i32 = 0o4000;

// ---------------------------------------------------------------------------------------------
// poll y señales
// ---------------------------------------------------------------------------------------------

#[repr(C)]
pub struct PollFd {
    pub fd: c_int,
    pub eventos: c_short,
    pub devueltos: c_short,
}
/// En usbfs, "se puede escribir" quiere decir "hay pedidos terminados para cosechar".
pub const POLLOUT: c_short = 0x004;
pub const POLLERR: c_short = 0x008;
pub const POLLHUP: c_short = 0x010;

pub const SIGHUP: c_int = 1;
pub const SIGINT: c_int = 2;
pub const SIGTERM: c_int = 15;

#[cfg(test)]
mod pruebas {
    use super::*;

    /// Los números que da el compilador de C en x86_64 (sacados de los headers de Linux).
    #[test]
    fn numeros_de_ioctl_como_en_c() {
        assert_eq!(std::mem::size_of::<UsbControl>(), 24);
        assert_eq!(std::mem::size_of::<UsbUrb>(), 56);
        assert_eq!(USBDEVFS_CONTROL, 0xc018_5500);
        assert_eq!(USBDEVFS_SUBMITURB, 0x8038_550a);
        assert_eq!(USBDEVFS_DISCARDURB, 0x550b);
        assert_eq!(USBDEVFS_REAPURBNDELAY, 0x4008_550d);
        assert_eq!(USBDEVFS_CLAIMINTERFACE, 0x8004_550f);
        assert_eq!(USBDEVFS_IOCTL, 0xc010_5512);
        assert_eq!(USBDEVFS_RESET, 0x5514);
        assert_eq!(USBDEVFS_CLEAR_HALT, 0x8004_5515);
        assert_eq!(USBDEVFS_DISCONNECT, 0x5516);
        assert_eq!(USBDEVFS_CONNECT, 0x5517);
        assert_eq!(USBDEVFS_DISCONNECT_CLAIM, 0x8108_551b);
        assert_eq!(std::mem::size_of::<IfReq>(), 40);
        assert_eq!(TUNSETIFF, 0x4004_54ca);
        assert_eq!(TUNSETLINK, 0x4004_54cd);
    }

    #[test]
    fn nombres_de_interfaz() {
        assert_eq!(IfReq::con_nombre("rtlmon0").unwrap().nombre(), "rtlmon0");
        assert!(IfReq::con_nombre("").is_err());
        assert!(IfReq::con_nombre("un-nombre-muy-largo").is_err());
        assert!(IfReq::con_nombre("a/b").is_err());
    }

    /// Dónde cae cada campo de `usbdevfs_urb` en x86_64 (con el relleno que pone C).
    #[test]
    fn urb_como_en_c() {
        let u = UsbUrb {
            tipo: 0,
            endpoint: 0,
            estado: 0,
            banderas: 0,
            buffer: std::ptr::null_mut(),
            largo_buffer: 0,
            largo_real: 0,
            cuadro_inicial: 0,
            paquetes_iso: 0,
            errores: 0,
            senal: 0,
            contexto: std::ptr::null_mut(),
        };
        let base = &u as *const UsbUrb as usize;
        let pos = |p: *const u8| p as usize - base;
        assert_eq!(pos(&u.estado as *const i32 as *const u8), 4);
        assert_eq!(pos(&u.buffer as *const _ as *const u8), 16);
        assert_eq!(pos(&u.largo_real as *const i32 as *const u8), 28);
        assert_eq!(pos(&u.contexto as *const _ as *const u8), 48);
    }
}
