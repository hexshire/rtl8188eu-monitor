// SPDX-License-Identifier: GPL-2.0-only
//! USB desde espacio de usuario con usbfs: el kernel expone cada dispositivo USB como un
//! archivo en `/dev/bus/usb/BBB/DDD` (BBB = bus, DDD = número de dispositivo). Leyéndolo se
//! obtienen los descriptores; con `ioctl` se hacen las transferencias. Es lo mismo que usa
//! libusb por debajo, sin intermediarios.
//!
//! Ojo: acá no hay ninguna función para mandar datos por bulk OUT. Este programa no tiene cómo
//! pedirle a la antena que transmita una trama, aunque quisiera.

use crate::sys::{self, *};
use std::ffi::c_void;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::unix::fs::FileExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------------------------
// Encontrar el dispositivo: /sys/bus/usb/devices tiene una carpeta por dispositivo USB, con
// archivos de texto como idVendor, idProduct, busnum, devnum.
// ---------------------------------------------------------------------------------------------

pub struct Encontrado {
    pub sysfs: PathBuf,
    pub bus: u32,
    pub numero: u32,
    pub vendor: u16,
    pub producto: u16,
}

fn leer_texto(p: &Path, archivo: &str) -> Option<String> {
    fs::read_to_string(p.join(archivo))
        .ok()
        .map(|s| s.trim().to_string())
}

/// Todos los dispositivos USB enchufados cuyo (vendor, producto) esté en la lista.
pub fn buscar(ids: &[(u16, u16)]) -> io::Result<Vec<Encontrado>> {
    let mut lista = Vec::new();
    for entrada in fs::read_dir("/sys/bus/usb/devices")? {
        let p = entrada?.path();
        // Las carpetas con ':' son interfaces, no dispositivos.
        if p.file_name()
            .and_then(|n| n.to_str())
            .is_none_or(|n| n.contains(':'))
        {
            continue;
        }
        let hex = |a| leer_texto(&p, a).and_then(|s| u16::from_str_radix(&s, 16).ok());
        let (Some(vendor), Some(producto)) = (hex("idVendor"), hex("idProduct")) else {
            continue;
        };
        if !ids.contains(&(vendor, producto)) {
            continue;
        }
        let dec = |a| leer_texto(&p, a).and_then(|s| s.parse::<u32>().ok());
        if let (Some(bus), Some(numero)) = (dec("busnum"), dec("devnum")) {
            lista.push(Encontrado {
                sysfs: p,
                bus,
                numero,
                vendor,
                producto,
            });
        }
    }
    Ok(lista)
}

/// La carpeta de sysfs de una interfaz: `<dispositivo>/<nombre-del-dispositivo>:<config>.<n>`.
pub fn carpeta_interfaz(sysfs: &Path, config: u8, interfaz: u8) -> PathBuf {
    let nombre = sysfs
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    sysfs.join(format!("{nombre}:{config}.{interfaz}"))
}

/// El driver del kernel atado a una interfaz (por ejemplo "rtl8xxxu"), si hay alguno: sysfs lo
/// muestra como un enlace simbólico `driver` que apunta a la carpeta del driver.
pub fn driver_de(carpeta_interfaz: &Path) -> Option<String> {
    fs::read_link(carpeta_interfaz.join("driver"))
        .ok()
        .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
}

/// Las interfaces de red que el kernel creó para una interfaz USB (por ejemplo `wlx020000aabbcc`).
pub fn interfaces_de_red(carpeta_interfaz: &Path) -> Vec<String> {
    fs::read_dir(carpeta_interfaz.join("net"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Descriptores
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Endpoint {
    /// Bit 7 = dirección (1 = IN, hacia la compu). Bits 0-3 = número.
    pub direccion: u8,
    /// 0 control, 1 isócrono, 2 bulk, 3 interrupt.
    pub tipo: u8,
    pub paquete_max: u16,
}

impl Endpoint {
    pub fn es_entrada(&self) -> bool {
        self.direccion & 0x80 != 0
    }
    pub fn tipo_texto(&self) -> &'static str {
        ["control", "isócrono", "bulk", "interrupt"][self.tipo as usize & 3]
    }
}

#[derive(Debug, Clone)]
pub struct Interfaz {
    pub numero: u8,
    pub alternativa: u8,
    pub clase: u8,
    pub subclase: u8,
    pub endpoints: Vec<Endpoint>,
}

#[derive(Debug, Clone)]
pub struct Configuracion {
    pub valor: u8,
    pub interfaces: Vec<Interfaz>,
}

/// Recorre los descriptores crudos. Cada descriptor empieza con 2 bytes: su largo y su tipo
/// (1 dispositivo, 2 configuración, 4 interfaz, 5 endpoint; hay otros que ignoramos).
pub fn interpretar_descriptores(crudo: &[u8]) -> Vec<Configuracion> {
    let mut configs: Vec<Configuracion> = Vec::new();
    let mut i = 0;
    while i + 2 <= crudo.len() {
        let largo = crudo[i] as usize;
        let tipo = crudo[i + 1];
        if largo < 2 || i + largo > crudo.len() {
            break;
        }
        let d = &crudo[i..i + largo];
        match tipo {
            2 if largo >= 9 => configs.push(Configuracion {
                valor: d[5],
                interfaces: Vec::new(),
            }),
            4 if largo >= 9 => {
                if let Some(c) = configs.last_mut() {
                    c.interfaces.push(Interfaz {
                        numero: d[2],
                        alternativa: d[3],
                        clase: d[5],
                        subclase: d[6],
                        endpoints: Vec::new(),
                    });
                }
            }
            5 if largo >= 7 => {
                if let Some(itf) = configs.last_mut().and_then(|c| c.interfaces.last_mut()) {
                    itf.endpoints.push(Endpoint {
                        direccion: d[2],
                        tipo: d[3] & 3,
                        paquete_max: u16::from_le_bytes([d[4], d[5]]) & 0x7ff,
                    });
                }
            }
            _ => {}
        }
        i += largo;
    }
    configs
}

pub fn clase_texto(clase: u8) -> &'static str {
    match clase {
        0xff => "Vendor Specific (protocolo propio de Realtek)",
        0xe0 => "Wireless Controller",
        _ => "otra",
    }
}

// ---------------------------------------------------------------------------------------------
// El dispositivo abierto
// ---------------------------------------------------------------------------------------------

pub struct Dispositivo {
    archivo: File,
    pub sysfs: PathBuf,
}

const ESPERA_CONTROL_MS: u32 = 500;

impl Dispositivo {
    pub fn abrir(e: &Encontrado) -> io::Result<Dispositivo> {
        let ruta = format!("/dev/bus/usb/{:03}/{:03}", e.bus, e.numero);
        let archivo = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&ruta)
            .map_err(|err| {
                io::Error::new(
                    err.kind(),
                    format!("no pude abrir {ruta}: {err} (¿falta sudo?)"),
                )
            })?;
        Ok(Dispositivo {
            archivo,
            sysfs: e.sysfs.clone(),
        })
    }

    pub(crate) fn fd(&self) -> i32 {
        self.archivo.as_raw_fd()
    }

    /// Leer el archivo de usbfs devuelve el descriptor de dispositivo seguido de TODAS las
    /// configuraciones, no sólo la activa.
    pub fn descriptores(&self) -> io::Result<Vec<Configuracion>> {
        let mut crudo = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = self.archivo.read_at(&mut buf, crudo.len() as u64)?;
            if n == 0 {
                break;
            }
            crudo.extend_from_slice(&buf[..n]);
        }
        Ok(interpretar_descriptores(&crudo))
    }

    /// La configuración activa, según sysfs (0 = ninguna).
    pub fn configuracion_activa(&self) -> io::Result<u8> {
        let s = fs::read_to_string(self.sysfs.join("bConfigurationValue"))?;
        Ok(s.trim().parse().unwrap_or(0))
    }

    /// Le manda un ioctl al driver de una interfaz (desconectar, volver a conectar).
    fn ioctl_de_interfaz(&self, interfaz: u8, codigo: std::os::raw::c_ulong) -> io::Result<i32> {
        let mut pedido = UsbIoctl {
            interfaz: interfaz as i32,
            codigo: codigo as i32,
            datos: std::ptr::null_mut(),
        };
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_IOCTL, &mut pedido) })
    }

    /// Si hay un driver del kernel atado a la interfaz, lo desata. Sin driver: no hace nada.
    pub fn soltar_driver_del_kernel(&self, interfaz: u8) -> io::Result<()> {
        match self.ioctl_de_interfaz(interfaz, USBDEVFS_DISCONNECT) {
            Ok(_) => Ok(()),
            Err(e) if e.raw_os_error() == Some(ENODATA) => Ok(()), // no había driver
            Err(e) => Err(e),
        }
    }

    /// Le pide al kernel que busque de nuevo un driver para la interfaz (lo contrario de
    /// soltar_driver_del_kernel). Así vuelve `rtl8xxxu` y reaparece la interfaz `wlx...`.
    pub fn reconectar_driver_del_kernel(&self, interfaz: u8) -> io::Result<()> {
        self.ioctl_de_interfaz(interfaz, USBDEVFS_CONNECT)
            .map(|_| ())
    }

    /// Reclama la interfaz sólo si no la tiene nadie (si no, da EBUSY).
    pub fn reclamar_si_esta_libre(&self, interfaz: u8) -> io::Result<()> {
        let mut n = interfaz as u32;
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_CLAIMINTERFACE, &mut n) }).map(|_| ())
    }

    /// Desata a cualquier driver del kernel de la interfaz y la reclama para nosotros, atómico.
    /// Salvo que la tenga otro programa por usbfs: entonces da EBUSY.
    pub fn reclamar(&self, interfaz: u8) -> io::Result<()> {
        let mut pedido = UsbDesconectarYReclamar {
            interfaz: interfaz as u32,
            banderas: DESCONECTAR_SALVO_DRIVER,
            driver: [0; 256],
        };
        pedido.driver[..5].copy_from_slice(b"usbfs");
        let r = chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_DISCONNECT_CLAIM, &mut pedido) });
        match r {
            Ok(_) => Ok(()),
            // Kernels muy viejos no tienen DISCONNECT_CLAIM: hacerlo en dos pasos.
            Err(e) if e.raw_os_error() == Some(ENOTTY) => {
                self.soltar_driver_del_kernel(interfaz)?;
                self.reclamar_si_esta_libre(interfaz)
            }
            Err(e) => Err(e),
        }
    }

    /// Reset del puerto USB: la placa se reinicia como si se la desenchufara y enchufara, pero
    /// sigue siendo el mismo dispositivo (mismo número, mismo archivo).
    pub fn reiniciar_usb(&self) -> io::Result<()> {
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_RESET) }).map(|_| ())
    }

    /// Destraba un endpoint que quedó en "stall" (la placa contestó STALL a un pedido).
    pub fn destrabar(&self, endpoint: u8) -> io::Result<()> {
        let mut e = endpoint as u32;
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_CLEAR_HALT, &mut e) }).map(|_| ())
    }

    pub fn liberar(&self, interfaz: u8) -> io::Result<()> {
        let mut n = interfaz as u32;
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_RELEASEINTERFACE, &mut n) }).map(|_| ())
    }

    fn control(
        &self,
        tipo: u8,
        pedido: u8,
        valor: u16,
        indice: u16,
        datos: *mut u8,
        largo: usize,
    ) -> io::Result<usize> {
        let mut c = UsbControl {
            tipo_pedido: tipo,
            pedido,
            valor,
            indice,
            largo: largo as u16,
            espera_ms: ESPERA_CONTROL_MS,
            datos: datos as *mut c_void,
        };
        chequear(unsafe { sys::ioctl(self.fd(), USBDEVFS_CONTROL, &mut c) }).map(|n| n as usize)
    }

    /// Control transfer de lectura "vendor" (bmRequestType 0xC0: hacia la compu, vendor, al dispositivo).
    pub fn control_leer(
        &self,
        pedido: u8,
        valor: u16,
        indice: u16,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        self.control(0xc0, pedido, valor, indice, buf.as_mut_ptr(), buf.len())
    }

    /// Control transfer de escritura "vendor" (bmRequestType 0x40).
    pub fn control_escribir(
        &self,
        pedido: u8,
        valor: u16,
        indice: u16,
        datos: &[u8],
    ) -> io::Result<usize> {
        // usbfs copia los datos; el puntero no se escribe aunque el tipo diga *mut.
        self.control(
            0x40,
            pedido,
            valor,
            indice,
            datos.as_ptr() as *mut u8,
            datos.len(),
        )
    }
}

// ---------------------------------------------------------------------------------------------
// Varios pedidos bulk IN en vuelo a la vez
// ---------------------------------------------------------------------------------------------

/// Una "cola" de pedidos bulk IN asíncronos. Con un solo pedido a la vez
/// hay un hueco entre que llega una trama y pedimos la siguiente; si en ese hueco
/// llegan muchas, se llena la memoria de la antena (unos 9 KB) y se pierden. Con varios pedidos
/// esperando siempre hay uno listo. Es lo mismo que hace rtl8xxxu (32 pedidos).
pub struct ColaBulk<'a> {
    disp: &'a Dispositivo,
    // Box: cada pedido tiene que quedarse quieto en memoria mientras el kernel lo tiene, porque
    // el kernel nos devuelve su dirección. Un Vec<UsbUrb> podría mudarse al crecer.
    #[allow(clippy::vec_box)]
    pedidos: Vec<Box<UsbUrb>>,
    buffers: Vec<Vec<u8>>,
    en_vuelo: Vec<bool>,
}

/// Lo que devuelve `ColaBulk::esperar`.
pub enum Cosecha {
    /// No terminó ningún pedido en el tiempo de espera.
    Nada,
    /// El pedido `indice` trajo `largo` bytes (leerlos con `datos`, después `reenviar`).
    Datos { indice: usize, largo: usize },
    /// El pedido terminó con error `errno` (ya se volvió a mandar si era un error pasajero).
    Error { errno: i32, pasajero: bool },
}

impl<'a> ColaBulk<'a> {
    pub fn nueva(
        disp: &'a Dispositivo,
        endpoint: u8,
        cantidad: usize,
        tamano: usize,
    ) -> io::Result<ColaBulk<'a>> {
        let mut cola = ColaBulk {
            disp,
            pedidos: Vec::with_capacity(cantidad),
            buffers: Vec::with_capacity(cantidad),
            en_vuelo: vec![false; cantidad],
        };
        for i in 0..cantidad {
            cola.buffers.push(vec![0u8; tamano]);
            cola.pedidos.push(Box::new(UsbUrb {
                tipo: URB_TIPO_BULK,
                endpoint,
                estado: 0,
                banderas: 0,
                buffer: std::ptr::null_mut(),
                largo_buffer: tamano as i32,
                largo_real: 0,
                cuadro_inicial: 0,
                paquetes_iso: 0,
                errores: 0,
                senal: 0,
                // El número de pedido viaja como "contexto" y vuelve igual al cosecharlo.
                contexto: i as *mut c_void,
            }));
        }
        for i in 0..cantidad {
            cola.mandar(i)?;
        }
        Ok(cola)
    }

    fn mandar(&mut self, i: usize) -> io::Result<()> {
        let buffer = self.buffers[i].as_mut_ptr() as *mut c_void;
        let pedido = &mut self.pedidos[i];
        pedido.buffer = buffer;
        pedido.estado = 0;
        pedido.largo_real = 0;
        let puntero: *mut UsbUrb = &mut **pedido;
        chequear(unsafe { sys::ioctl(self.disp.fd(), USBDEVFS_SUBMITURB, puntero) })?;
        self.en_vuelo[i] = true;
        Ok(())
    }

    /// Recupera un pedido terminado, si hay alguno, sin esperar.
    fn cosechar(&mut self) -> io::Result<Option<usize>> {
        let mut terminado: *mut UsbUrb = std::ptr::null_mut();
        match chequear(unsafe {
            sys::ioctl(self.disp.fd(), USBDEVFS_REAPURBNDELAY, &mut terminado)
        }) {
            Ok(_) => {}
            Err(e) if e.raw_os_error() == Some(EAGAIN) => return Ok(None),
            Err(e) => return Err(e),
        }
        // El kernel nos devuelve la dirección del pedido que le dimos; el contexto dice cuál es.
        let i = unsafe { (*terminado).contexto as usize };
        if i >= self.pedidos.len() {
            return Err(io::Error::other("usbfs devolvió un pedido desconocido"));
        }
        self.en_vuelo[i] = false;
        Ok(Some(i))
    }

    /// Espera hasta `espera_ms` a que la antena mande algo.
    pub fn esperar(&mut self, espera_ms: i32) -> io::Result<Cosecha> {
        let mut listo = self.cosechar()?;
        if listo.is_none() {
            // poll sobre el archivo de usbfs: POLLOUT = "hay pedidos terminados".
            let mut pfd = PollFd {
                fd: self.disp.fd(),
                eventos: POLLOUT,
                devueltos: 0,
            };
            match chequear(unsafe { sys::poll(&mut pfd, 1, espera_ms) }) {
                Ok(0) => return Ok(Cosecha::Nada),
                Ok(_) => {}
                // Ctrl+C interrumpe el poll: no es un error, el que llama mira si hay que salir.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(Cosecha::Nada),
                Err(e) => return Err(e),
            }
            if pfd.devueltos & POLLOUT == 0 && pfd.devueltos & (POLLERR | POLLHUP) != 0 {
                return Err(io::Error::other("la antena se desconectó del USB"));
            }
            listo = self.cosechar()?;
        }
        let Some(i) = listo else {
            return Ok(Cosecha::Nada);
        };
        let estado = self.pedidos[i].estado;
        if estado == 0 {
            let largo = (self.pedidos[i].largo_real.max(0) as usize).min(self.buffers[i].len());
            return Ok(Cosecha::Datos { indice: i, largo });
        }
        // Errores del bus que el kernel también trata como pasajeros (rtl8xxxu_rx_complete):
        // se descarta lo que vino y se vuelve a pedir. Un "stall" (EPIPE) el kernel no lo
        // reintenta: ese pedido se pierde para siempre, y si les pasa a todos, rtl8xxxu deja de
        // recibir. Acá se destraba el endpoint y se sigue.
        let errno = -estado;
        let mut pasajero = matches!(errno, EPROTO | EILSEQ | ETIME | EOVERFLOW);
        if errno == EPIPE {
            pasajero = self.disp.destrabar(self.pedidos[i].endpoint).is_ok();
        }
        if pasajero {
            self.mandar(i)?;
        }
        Ok(Cosecha::Error { errno, pasajero })
    }

    /// Los datos de un pedido que volvió con `Cosecha::Datos`.
    pub fn datos(&self, indice: usize, largo: usize) -> &[u8] {
        &self.buffers[indice][..largo]
    }

    /// Vuelve a mandar el pedido, para que la antena tenga dónde poner la próxima trama.
    pub fn reenviar(&mut self, indice: usize) -> io::Result<()> {
        self.mandar(indice)
    }

    pub fn en_vuelo(&self) -> usize {
        self.en_vuelo.iter().filter(|&&v| v).count()
    }
}

impl Drop for ColaBulk<'_> {
    /// Al terminar hay que cancelar los pedidos que siguen en vuelo y cosecharlos: si no, el
    /// kernel los seguiría teniendo apuntando a buffers que Rust ya liberó.
    fn drop(&mut self) {
        for i in 0..self.pedidos.len() {
            if self.en_vuelo[i] {
                let puntero: *mut UsbUrb = &mut *self.pedidos[i];
                unsafe { sys::ioctl(self.disp.fd(), USBDEVFS_DISCARDURB, puntero) };
            }
        }
        let tope = Instant::now() + Duration::from_secs(1);
        while self.en_vuelo() > 0 && Instant::now() < tope {
            match self.cosechar() {
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    }
}
