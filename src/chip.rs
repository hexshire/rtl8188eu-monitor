// SPDX-License-Identifier: GPL-2.0-only
// Derivado del driver rtl8xxxu de Linux:
//   Copyright (c) 2014 - 2017 Jes Sorensen <Jes.Sorensen@gmail.com>
//   Partes: Copyright (c) 2007 - 2011 Realtek Corporation. All rights reserved.
//! La antena: tomarla, encenderla, cargarle el firmware, configurarla para escuchar todo, cambiar
//! de canal, y apagarla y devolvérsela al kernel. Arriba de `usb.rs` (cómo hablar USB) y de
//! `registros.rs` / `tablas.rs` (qué decir). El orden sigue a `rtl8xxxu_init_device` del kernel,
//! sin lo que sólo sirve para transmitir (docs/NOTAS.md §4 explica cada paso).

use crate::efuse;
use crate::firmware::Firmware;
use crate::red;
use crate::registros::*;
use crate::sys::EBUSY;
use crate::tablas;
use crate::usb::{self, Dispositivo};
use std::cell::Cell;
use std::fs;
use std::io;
use std::path::Path;
use std::thread::sleep;
use std::time::Duration;

/// La TP-Link TL-WN722N v2/v3. Otras placas con RTL8188EU tienen otros IDs (el kernel conoce
/// unas 20); se pueden probar con RTL8188EU_ID=vvvv:pppp, pero sólo esta se probó.
pub const ID_TL_WN722N: (u16, u16) = (0x2357, 0x010c);

/// El pedido de control que usa Realtek para leer y escribir registros (REALTEK_USB_CMD_REQ).
const PEDIDO_REGISTRO: u8 = 0x05;
/// Para escribir de a muchos bytes (firmware) el kernel usa bloques de 196 en el 8188E.
const BLOQUE_ESCRITURA: usize = 196;

pub struct Antena {
    usb: Dispositivo,
    pub interfaz: u8,
    pub ep_entrada: u8,
    pub tamano_paquete: u16,
    pub salidas_bulk: usize,
    /// El driver del kernel que tenía la antena antes (normalmente "rtl8xxxu").
    pub driver_original: Option<String>,
    /// Ya se apagó y se devolvió (para no hacerlo dos veces; ver `Drop`).
    devuelta: bool,
    /// El último valor escrito en el registro 0x18 de la radio (canal), para no tener que
    /// leerlo en cada salto: leer la radio son 6 control transfers, escribirla 1.
    rf_canal: Cell<Option<u32>>,
}

/// Lo que dice el registro SYS_CFG del chip.
pub struct Chip {
    pub version: u8,
    pub fabrica: &'static str,
    pub de_prueba: bool,
}

impl Chip {
    pub fn version_letra(&self) -> char {
        (b'A' + self.version) as char
    }
}

fn error(texto: String) -> io::Error {
    io::Error::other(texto)
}

/// println! que no explota si la salida se cerró (por ejemplo, se cortó el SSH): se usa al
/// soltar la antena, que tiene que terminar pase lo que pase.
fn decir(texto: &str) {
    use std::io::Write;
    let _ = writeln!(io::stdout(), "{texto}");
}

fn ids_buscados() -> io::Result<Vec<(u16, u16)>> {
    let mut ids = vec![ID_TL_WN722N];
    if let Ok(s) = std::env::var("RTL8188EU_ID") {
        let par = s
            .split_once(':')
            .and_then(|(v, p)| {
                Some((
                    u16::from_str_radix(v, 16).ok()?,
                    u16::from_str_radix(p, 16).ok()?,
                ))
            })
            .ok_or_else(|| {
                error(format!(
                    "RTL8188EU_ID={s}: tiene que ser vvvv:pppp en hexadecimal"
                ))
            })?;
        ids.push(par);
    }
    Ok(ids)
}

/// ¿Alguien está usando esta interfaz de red? En modo monitor (tipo 803 = radiotap) la está
/// usando otro programa que escucha; con rutas IPv4, está conectada a una red.
fn en_uso(red: &str) -> Option<String> {
    let tipo = fs::read_to_string(format!("/sys/class/net/{red}/type")).unwrap_or_default();
    if tipo.trim() == "803" {
        return Some(format!(
            "{red} está en modo monitor (¿la usa otro programa?)"
        ));
    }
    let con_rutas = fs::read_to_string("/proc/net/route")
        .map(|s| {
            s.lines()
                .skip(1)
                .any(|l| l.split_whitespace().next() == Some(red))
        })
        .unwrap_or(false);
    con_rutas.then(|| format!("{red} está conectada a una red"))
}

impl Antena {
    /// Busca la antena, se fija que nadie la esté usando, se la saca a rtl8xxxu y se queda con
    /// ella. Al sacársela, rtl8xxxu la apaga (y el kernel le hace un reset USB): arrancamos de cero.
    pub fn tomar() -> io::Result<Antena> {
        let lista = usb::buscar(&ids_buscados()?)?;
        let e = match lista.as_slice() {
            [] => return Err(error(
                "no encontré la antena (TP-Link TL-WN722N v2/v3, USB 2357:010c): ¿está enchufada?"
                    .into(),
            )),
            [e] => e,
            _ => {
                return Err(error(
                    "hay más de una antena; por ahora manejo una sola".into(),
                ))
            }
        };
        println!(
            "antena {:04x}:{:04x} en bus {} dispositivo {} ({})",
            e.vendor,
            e.producto,
            e.bus,
            e.numero,
            e.sysfs.display()
        );
        let usb = Dispositivo::abrir(e)?;
        let config = usb.configuracion_activa()?;
        let configs = usb.descriptores()?;
        let itf = configs
            .iter()
            .find(|c| c.valor == config)
            .and_then(|c| {
                c.interfaces
                    .iter()
                    .find(|i| i.clase == 0xff && i.alternativa == 0)
            })
            .ok_or_else(|| {
                error(format!(
                    "la configuración {config} no tiene la interfaz de Realtek"
                ))
            })?
            .clone();
        let carpeta = usb::carpeta_interfaz(&e.sysfs, config, itf.numero);
        // Seguro: si la antena está en uso (otro programa escucha con ella, o está conectada a una
        // red), tomarla cortaría lo que esté haciendo. No lo hago salvo pedido explícito.
        let ocupada: Vec<String> = usb::interfaces_de_red(&carpeta)
            .iter()
            .filter_map(|r| en_uso(r))
            .collect();
        if !ocupada.is_empty() && std::env::var_os("RTL8188EU_FORZAR").is_none() {
            return Err(error(format!(
                "{}. Si la tomo, eso se corta. Pará primero al que la usa, o si es a propósito, \
                 correlo con RTL8188EU_FORZAR=1",
                ocupada.join("; ")
            )));
        }
        let entrada = itf
            .endpoints
            .iter()
            .find(|ep| ep.es_entrada() && ep.tipo == 2)
            .ok_or_else(|| error("la antena no tiene endpoint bulk IN".into()))?
            .clone();
        let salidas_bulk = itf
            .endpoints
            .iter()
            .filter(|ep| !ep.es_entrada() && ep.tipo == 2)
            .count();
        let driver_original = Antena::sacarsela_al_kernel(&usb, &carpeta, itf.numero)?;
        if let Some(d) = &driver_original {
            println!("se la saqué al driver del kernel ({d})");
        }
        Ok(Antena {
            usb,
            interfaz: itf.numero,
            ep_entrada: entrada.direccion,
            tamano_paquete: entrada.paquete_max,
            salidas_bulk,
            driver_original,
            devuelta: false,
            rf_canal: Cell::new(None),
        })
    }

    /// Reclama la interfaz USB para nosotros. Si la tiene rtl8xxxu, primero hace que pare: sacarle
    /// la antena en plena marcha es peligroso (ver `red`). Devuelve qué driver la tenía.
    fn sacarsela_al_kernel(
        usb: &Dispositivo,
        carpeta: &Path,
        interfaz: u8,
    ) -> io::Result<Option<String>> {
        for _ in 0..3 {
            let Some(driver) = usb::driver_de(carpeta) else {
                match usb.reclamar_si_esta_libre(interfaz) {
                    Ok(()) => return Ok(None),
                    // Estaba libre y el kernel la tomó justo ahora (recién enchufada): se vuelve a
                    // empezar, para no sacársela mientras la está armando.
                    Err(e) if e.raw_os_error() == Some(EBUSY) => {
                        sleep(Duration::from_secs(1));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };
            let r = red::aquietar(carpeta).and_then(|_| usb.reclamar(interfaz));
            if r.is_err() {
                red::volver_a_levantar(carpeta);
            }
            return r.map(|_| Some(driver)).map_err(|e| match e.raw_os_error() {
                // Si la tiene otro programa por usbfs, el kernel no deja sacársela.
                Some(EBUSY) => error(
                    "otro programa está usando la antena (¿hay otro rtl8188eu corriendo?)".into(),
                ),
                _ => e,
            });
        }
        Err(error("el kernel no suelta la antena".into()))
    }

    pub fn usb(&self) -> &Dispositivo {
        &self.usb
    }

    /// Apaga la radio y le devuelve la antena al kernel: rtl8xxxu la vuelve a tomar y reaparece
    /// la interfaz `wlx...` como si nada.
    pub fn devolver(mut self) -> io::Result<()> {
        let r = self.soltar();
        self.devuelta = true;
        r
    }

    fn soltar(&self) -> io::Result<()> {
        let apagada = self.apagar();
        let liberada = self.usb.liberar(self.interfaz);
        // Como hace rtl8xxxu al soltarla: un reset USB, para que el próximo driver la encuentre
        // como recién enchufada.
        if let Err(e) = self.usb.reiniciar_usb() {
            decir(&format!("aviso: el reset USB falló ({e}); sigo igual"));
        }
        // Que el kernel le vuelva a buscar driver. También si cuando la tomamos no tenía ninguno: pasa
        // si otro rtl8188eu se cortó sin devolverla (kill -9), y sin esto quedaría sin driver hasta
        // desenchufarla.
        let reconectada = match self.usb.reconectar_driver_del_kernel(self.interfaz) {
            // EBUSY: el reset ya hizo que el kernel la volviera a tomar.
            Err(e) if e.raw_os_error() == Some(crate::sys::EBUSY) => Ok(()),
            r => r,
        };
        if reconectada.is_ok() {
            match &self.driver_original {
                Some(d) => decir(&format!("le devolví la antena a {d}")),
                None => decir("le devolví la antena al kernel (cuando la tomé no tenía driver)"),
            }
        }
        apagada.and(liberada).and(reconectada)
    }

    // -----------------------------------------------------------------------------------------
    // Registros: un control transfer "vendor" con bRequest 0x05 y la dirección en wValue
    // (docs/NOTAS.md §2). Todo en little endian.
    // -----------------------------------------------------------------------------------------

    fn leer(&self, dir: u16, buf: &mut [u8]) -> io::Result<()> {
        let n = self.usb.control_leer(PEDIDO_REGISTRO, dir, 0, buf)?;
        if n != buf.len() {
            return Err(error(format!(
                "registro {dir:#06x}: pedí {} bytes y llegaron {n}",
                buf.len()
            )));
        }
        Ok(())
    }
    fn escribir(&self, dir: u16, datos: &[u8]) -> io::Result<()> {
        let n = self.usb.control_escribir(PEDIDO_REGISTRO, dir, 0, datos)?;
        if n != datos.len() {
            return Err(error(format!(
                "registro {dir:#06x}: mandé {} bytes y entraron {n}",
                datos.len()
            )));
        }
        Ok(())
    }
    pub fn leer8(&self, dir: u16) -> io::Result<u8> {
        let mut b = [0u8; 1];
        self.leer(dir, &mut b)?;
        Ok(b[0])
    }
    pub fn leer16(&self, dir: u16) -> io::Result<u16> {
        let mut b = [0u8; 2];
        self.leer(dir, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }
    pub fn leer32(&self, dir: u16) -> io::Result<u32> {
        let mut b = [0u8; 4];
        self.leer(dir, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    pub fn escribir8(&self, dir: u16, v: u8) -> io::Result<()> {
        self.escribir(dir, &[v])
    }
    pub fn escribir16(&self, dir: u16, v: u16) -> io::Result<()> {
        self.escribir(dir, &v.to_le_bytes())
    }
    pub fn escribir32(&self, dir: u16, v: u32) -> io::Result<()> {
        self.escribir(dir, &v.to_le_bytes())
    }
    /// Leer, cambiar unos bits y volver a escribir ("read-modify-write").
    fn cambiar8(&self, dir: u16, sacar: u8, poner: u8) -> io::Result<()> {
        let v = self.leer8(dir)?;
        self.escribir8(dir, (v & !sacar) | poner)
    }
    fn cambiar16(&self, dir: u16, sacar: u16, poner: u16) -> io::Result<()> {
        let v = self.leer16(dir)?;
        self.escribir16(dir, (v & !sacar) | poner)
    }
    pub fn cambiar32(&self, dir: u16, sacar: u32, poner: u32) -> io::Result<()> {
        let v = self.leer32(dir)?;
        self.escribir32(dir, (v & !sacar) | poner)
    }
    /// Escribe muchos bytes seguidos (para el firmware), en bloques de 196.
    fn escribir_bloque(&self, dir: u16, datos: &[u8]) -> io::Result<()> {
        for (i, trozo) in datos.chunks(BLOQUE_ESCRITURA).enumerate() {
            self.escribir(dir + (i * BLOQUE_ESCRITURA) as u16, trozo)?;
        }
        Ok(())
    }
    /// Espera (preguntando) a que se cumpla una condición sobre un registro de 32 bits.
    fn esperar32(
        &self,
        dir: u16,
        intentos: usize,
        cada: Duration,
        ok: impl Fn(u32) -> bool,
    ) -> io::Result<bool> {
        for _ in 0..intentos {
            if ok(self.leer32(dir)?) {
                return Ok(true);
            }
            if !cada.is_zero() {
                sleep(cada);
            }
        }
        Ok(false)
    }

    // -----------------------------------------------------------------------------------------
    // La radio no está en el mapa de registros: se le habla por un bus serie interno de 3 cables
    // que maneja el baseband. Escribir es 1 escritura; leer son 4 (docs/NOTAS.md §2).
    // -----------------------------------------------------------------------------------------

    pub fn rf_escribir(&self, reg: u8, valor: u32) -> io::Result<()> {
        self.escribir32(LSSI_PARM, ((reg as u32) << 20) | (valor & 0xfffff))?;
        sleep(Duration::from_micros(1));
        Ok(())
    }

    pub fn rf_leer(&self, reg: u8) -> io::Result<u32> {
        let original = self.leer32(HSSI_PARM2)?;
        let pedido = (original & !HSSI_DIRECCION) | ((reg as u32) << 23) | HSSI_FLANCO_LECTURA;
        // El flanco de subida del bit 31, con la dirección puesta, dispara la lectura.
        self.escribir32(HSSI_PARM2, original & !HSSI_FLANCO_LECTURA)?;
        sleep(Duration::from_micros(10));
        self.escribir32(HSSI_PARM2, pedido)?;
        sleep(Duration::from_micros(100));
        self.escribir32(HSSI_PARM2, original | HSSI_FLANCO_LECTURA)?;
        sleep(Duration::from_micros(10));
        let modo_pi = self.leer32(HSSI_PARM1)? & HSSI_PARM1_PI != 0;
        let v = self.leer32(if modo_pi { HSPI_LECTURA } else { LSSI_LECTURA })?;
        Ok(v & 0xfffff)
    }

    // -----------------------------------------------------------------------------------------
    // Identidad y eFuse
    // -----------------------------------------------------------------------------------------

    pub fn identificar(&self) -> io::Result<Chip> {
        let cfg = self.leer32(SYS_CFG)?;
        Ok(Chip {
            version: ((cfg >> 12) & 0xf) as u8,
            fabrica: if cfg & (1 << 19) != 0 { "UMC" } else { "TSMC" },
            de_prueba: cfg & (1 << 23) != 0,
        })
    }

    /// Lee el eFuse entero y arma el mapa lógico (`efuse.rs`).
    pub fn leer_efuse(&self) -> io::Result<[u8; efuse::LARGO_MAPA]> {
        self.escribir8(EFUSE_ACCESS, 0x69)?; // "abrir" el eFuse
                                             // Alimentación de 1,2 V, el cargador y su reloj: el kernel los prende si no lo estaban.
        self.cambiar16(SYS_ISO_CTRL, 0, ISO_PWC_EV12V)?;
        self.cambiar16(SYS_FUNC, 0, FUNC_ELDR)?;
        self.cambiar16(SYS_CLKR, 0, CLK_LOADER | CLK_ANA8M)?;
        let mapa = efuse::decodificar(|dir| self.efuse_byte(dir));
        self.escribir8(EFUSE_ACCESS, 0x00)?;
        mapa
    }

    /// Un byte del eFuse físico: escribir la dirección, bajar el bit 31 para pedir la lectura,
    /// y esperar a que el chip lo vuelva a subir ("listo").
    fn efuse_byte(&self, dir: u16) -> io::Result<u8> {
        self.escribir8(EFUSE_CTRL + 1, (dir & 0xff) as u8)?;
        self.cambiar8(EFUSE_CTRL + 2, 0x03, ((dir >> 8) & 0x03) as u8)?;
        self.cambiar8(EFUSE_CTRL + 3, 0x80, 0)?;
        if !self.esperar32(EFUSE_CTRL, 500, Duration::ZERO, |v| v & (1 << 31) != 0)? {
            return Err(error(format!(
                "el eFuse no contestó en la dirección {dir:#x}"
            )));
        }
        sleep(Duration::from_micros(50));
        Ok((self.leer32(EFUSE_CTRL)? & 0xff) as u8)
    }

    // -----------------------------------------------------------------------------------------
    // Encendido (docs/NOTAS.md §4, paso 1)
    // -----------------------------------------------------------------------------------------

    /// ¿El MAC ya estaba prendido? (lo mismo que mira el kernel antes de encender)
    pub fn mac_prendido(&self) -> io::Result<bool> {
        let cr = self.leer8(CR)?;
        let reloj = self.leer16(SYS_CLKR)?;
        Ok(cr != 0xea && reloj & CLK_MAC != 0)
    }

    /// La secuencia de encendido del 8188E: de "apagado" a "emulación" a "activo".
    pub fn encender(&self) -> io::Result<()> {
        // apagado -> emulación: sacar el modo suspendido.
        self.cambiar16(APS_FSMCO, (FSMCO_HW_SUSPEND | FSMCO_PCIE) as u16, 0)?;
        // emulación -> activo. Primero esperar a que la alimentación esté lista (bit 17).
        if !self.esperar32(APS_FSMCO, 500, Duration::from_micros(10), |v| {
            v & FSMCO_ENERGIA_LISTA != 0
        })? {
            return Err(error("la alimentación del chip no se puso lista".into()));
        }
        // Baseband en reset mientras se prende el resto.
        self.cambiar8(SYS_FUNC, (FUNC_BBRSTB | FUNC_BB_GLB_RSTN) as u8, 0)?;
        // Bit 23 de AFE_XTAL_CTRL: "schmitt trigger" del cristal.
        self.cambiar32(AFE_XTAL_CTRL, 0, 1 << 23)?;
        // El driver (no el hardware) maneja el apagado, y nada de suspender.
        self.cambiar16(APS_FSMCO, FSMCO_HW_POWERDOWN as u16, 0)?;
        self.cambiar16(APS_FSMCO, (FSMCO_HW_SUSPEND | FSMCO_PCIE) as u16, 0)?;
        // "Prendé el MAC": se pone el bit 8 y el chip lo baja cuando terminó.
        self.cambiar32(APS_FSMCO, 0, FSMCO_MAC_ENABLE)?;
        if !self.esperar32(APS_FSMCO, 500, Duration::from_micros(10), |v| {
            v & FSMCO_MAC_ENABLE == 0
        })? {
            return Err(error("el MAC no terminó de prender".into()));
        }
        // Regulador en modo normal.
        self.cambiar8(LPLDO_CTRL, 1 << 4, 0)?;
        // Prender los motores de DMA, el protocolo, el planificador y la seguridad. MAC_TX y
        // MAC_RX van más tarde: un error de diseño del 8188E hace que, si se prenden antes de
        // fijar el límite de la memoria de recepción, tome uno más grande que el real.
        self.escribir16(CR, CR_ENCENDIDO)
    }

    // -----------------------------------------------------------------------------------------
    // Memoria de paquetes (docs/NOTAS.md §4, paso 2). Es para transmitir, pero el kernel la arma
    // siempre y la memoria es una sola: la armamos igual para no dejar al chip en un estado raro.
    // -----------------------------------------------------------------------------------------

    fn preparar_memoria(&self) -> io::Result<()> {
        // Cuántas colas de transmisión hay depende de cuántos endpoints bulk OUT tenga: la
        // TL-WN722N tiene 2 (normal y alta).
        let (alta, normal, baja) = match self.salidas_bulk {
            0 => return Err(error("la antena no tiene endpoints bulk OUT".into())),
            1 => (true, false, false),
            2 => (true, true, false),
            _ => (true, true, true),
        };
        const PAGINAS: u32 = 0xa9; // TX_TOTAL_PAGE_NUM_8188E: 169 páginas de 128 bytes
        let hq = if alta { 0x29 } else { 0 };
        let nq = if normal { 0x1c } else { 0 };
        let lq = if baja { 0x1c } else { 0 };
        self.escribir32(RQPN_NPQ, nq)?;
        let publicas = PAGINAS - hq - lq - nq - 1;
        self.escribir32(RQPN, (1 << 31) | hq | (lq << 8) | (publicas << 16))?;
        // Qué cola de transmisión usa qué endpoint (rtl8xxxu_init_queue_priority).
        const ALTA: u16 = 3;
        const NORMAL: u16 = 2;
        const BAJA: u16 = 1;
        let (vo, vi, be, bk, mg, hi) = match self.salidas_bulk {
            1 => (ALTA, ALTA, ALTA, ALTA, ALTA, ALTA),
            2 => (ALTA, ALTA, NORMAL, NORMAL, ALTA, ALTA),
            _ => (ALTA, NORMAL, BAJA, BAJA, ALTA, ALTA),
        };
        let v = self.leer16(TRXDMA_CTRL)? & 0x7;
        self.escribir16(
            TRXDMA_CTRL,
            v | (vo << 4) | (vi << 6) | (be << 8) | (bk << 10) | (mg << 12) | (hi << 14),
        )?;
        // El límite de la memoria de recepción: 0x25ff = 9,5 KB para recibir.
        self.escribir16(TRXFF_BNDY + 2, 0x25ff)
    }

    /// La tabla de páginas encadenadas (LLT) de la memoria de transmisión: página i -> i+1, la
    /// última de TX apunta a 0xff, y el resto forma un anillo.
    fn armar_llt(&self) -> io::Result<()> {
        const ULTIMA_TX: u32 = 0xa9;
        const ULTIMA: u32 = 175;
        let escribir = |pagina: u32, siguiente: u32| -> io::Result<()> {
            self.escribir32(LLT_INIT, (1 << 30) | (pagina << 8) | siguiente)?;
            if !self.esperar32(LLT_INIT, 21, Duration::ZERO, |v| v & (3 << 30) == 0)? {
                return Err(error(format!("la tabla LLT no aceptó la página {pagina}")));
            }
            Ok(())
        };
        for p in 0..ULTIMA_TX {
            escribir(p, p + 1)?;
        }
        escribir(ULTIMA_TX, 0xff)?;
        for p in ULTIMA_TX + 1..ULTIMA {
            escribir(p, p + 1)?;
        }
        escribir(ULTIMA, ULTIMA_TX + 1)
    }

    // -----------------------------------------------------------------------------------------
    // Firmware (docs/NOTAS.md §5)
    // -----------------------------------------------------------------------------------------

    fn reiniciar_8051(&self) -> io::Result<()> {
        let f = self.leer16(SYS_FUNC)?;
        self.escribir16(SYS_FUNC, f & !FUNC_CPU)?;
        self.escribir16(SYS_FUNC, f | FUNC_CPU)
    }

    fn cargar_firmware(&self, fw: &Firmware) -> io::Result<()> {
        // Prender el 8051.
        self.cambiar16(SYS_FUNC, 0, FUNC_CPU)?;
        // Si ya hay un firmware corriendo desde RAM, frenarlo.
        if self.leer8(MCU_FW_DL)? as u32 & FW_EN_RAM != 0 {
            println!("  había un firmware corriendo: reinicio el 8051");
            self.escribir8(MCU_FW_DL, 0)?;
            self.reiniciar_8051()?;
        }
        // Abrir la ventana de carga, poner al 8051 en reset (bit 19) y borrar el checksum viejo.
        self.cambiar8(MCU_FW_DL, 0, FW_DL_HABILITADA as u8)?;
        self.cambiar32(MCU_FW_DL, 1 << 19, 0)?;
        self.cambiar8(MCU_FW_DL, 0, FW_CHECKSUM_OK as u8)?;
        // La ventana 0x1000-0x1fff muestra 4 KB de la RAM del 8051 por vez; qué página se ve lo
        // dicen los 3 bits de abajo del byte 2 de MCU_FW_DL.
        for (pagina, trozo) in fw.codigo.chunks(4096).enumerate() {
            self.cambiar8(MCU_FW_DL + 2, 0x07, pagina as u8)?;
            self.escribir_bloque(FW_VENTANA, trozo)?;
        }
        // Cerrar la ventana.
        self.cambiar16(MCU_FW_DL, FW_DL_HABILITADA as u16, 0)
    }

    fn arrancar_firmware(&self) -> io::Result<()> {
        // El chip calcula un checksum de lo que recibió y prende el bit 2 si da bien.
        if !self.esperar32(MCU_FW_DL, 1000, Duration::ZERO, |v| v & FW_CHECKSUM_OK != 0)? {
            return Err(error("el checksum del firmware no dio bien".into()));
        }
        // "Listo para arrancar", y reset del 8051 para que empiece a correr el código nuevo.
        self.cambiar32(MCU_FW_DL, FW_ARRANCO, FW_DL_LISTA)?;
        self.reiniciar_8051()?;
        // El firmware avisa que arrancó prendiendo el bit 6.
        if !self.esperar32(MCU_FW_DL, 1000, Duration::from_micros(100), |v| {
            v & FW_ARRANCO != 0
        })? {
            return Err(error("el firmware no arrancó".into()));
        }
        Ok(())
    }

    /// Carga y arranca el firmware, con reintentos como el kernel.
    pub fn poner_firmware(&self, fw: &Firmware) -> io::Result<()> {
        let mut ultimo = None;
        for intento in 1..=3 {
            match self
                .cargar_firmware(fw)
                .and_then(|_| self.arrancar_firmware())
            {
                Ok(()) => return Ok(()),
                Err(e) => {
                    println!("  intento {intento} de cargar el firmware: {e}");
                    ultimo = Some(e);
                }
            }
        }
        Err(ultimo.unwrap())
    }

    // -----------------------------------------------------------------------------------------
    // Tablas y radio (docs/NOTAS.md §4, pasos 4-6)
    // -----------------------------------------------------------------------------------------

    fn cargar_tablas(&self, cristal: u8) -> io::Result<()> {
        // MAC: registros de 8 bits.
        for &(r, v) in tablas::MAC {
            self.escribir8(r, v)?;
        }
        self.escribir16(MAX_AGGR_NUM, 0x0707)?;
        // Baseband: sacarlo de reset, prender la interfaz con la radio y la radio.
        self.cambiar16(SYS_FUNC, 0, FUNC_BB_GLB_RSTN | FUNC_BBRSTB | FUNC_DIO_RF)?;
        self.escribir8(RF_CTRL, RF_PRENDIDA)?;
        self.escribir8(
            SYS_FUNC,
            (FUNC_USBA | FUNC_USBD | FUNC_BB_GLB_RSTN | FUNC_BBRSTB) as u8,
        )?;
        for &(r, v) in tablas::BASEBAND.iter().chain(tablas::AGC) {
            self.escribir32(r, v)?;
            sleep(Duration::from_micros(1));
        }
        // El ajuste fino del cristal que midió la fábrica (6 bits, en dos campos iguales).
        if cristal != 0 {
            let c = cristal as u32 & 0x3f;
            self.cambiar32(AFE_XTAL_CTRL, XTAL_CAP_MASCARA, (c << 17) | (c << 11))?;
        }
        // La radio: preparar la interfaz serie (largos de dirección y dato), cargar su tabla y
        // devolver el bit RFENV como estaba.
        let rfenv = self.leer16(RF_SW_CTRL)? & RF_SW_RFENV;
        self.cambiar32(RF_INT_OE, 0, 1 << 20)?;
        self.cambiar32(RF_INT_OE, 0, 1 << 4)?;
        self.cambiar32(HSSI_PARM2, HSSI_3WIRE_LARGOS, 0)?;
        for &(r, v) in tablas::RADIO_A {
            match r {
                0xfe => sleep(Duration::from_millis(50)),
                0xfd => sleep(Duration::from_millis(5)),
                0xfc => sleep(Duration::from_millis(1)),
                0xf9..=0xfb => sleep(Duration::from_micros(50)),
                _ => self.rf_escribir(r, v)?,
            }
        }
        self.cambiar16(RF_SW_CTRL, RF_SW_RFENV, rfenv)?;
        // Las llaves de la antena (TX/RX) y el amplificador los maneja el baseband.
        self.escribir32(RF_SW_CTRL, 0x0700_0760)
    }

    /// Calibración del oscilador de la radio (el "LC"): se prende el bit 15 del registro de canal
    /// y la radio se calibra sola en 100 ms. Es interna: no transmite nada.
    fn calibrar_lc(&self) -> io::Result<()> {
        let lstf = self.leer32(OFDM1_LSTF)?;
        if lstf & LSTF_TX_CONTINUO != 0 {
            return Err(error(
                "la radio está en modo de transmisión continua: no la toco".into(),
            ));
        }
        self.escribir8(TXPAUSE, 0xff)?;
        let v = self.rf_leer(RF_CANAL)?;
        self.rf_escribir(RF_CANAL, v | RF_CALIBRAR_LC)?;
        sleep(Duration::from_millis(100));
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Todo junto
    // -----------------------------------------------------------------------------------------

    /// Deja la antena escuchando todo en el canal pedido. Devuelve si el MAC estaba prendido
    /// antes (normalmente no: rtl8xxxu la apaga al soltarla).
    pub fn inicializar(&self, fw: &Firmware, cristal: u8, canal: u8) -> io::Result<bool> {
        let estaba = self.mac_prendido()?;
        println!("  1. encender");
        self.encender()?;
        println!("  2. memoria de paquetes");
        self.preparar_memoria()?;
        println!("  3. firmware ({} bytes)", fw.codigo.len());
        self.poner_firmware(fw)?;
        println!("  4. tablas de MAC, baseband, AGC y radio");
        self.cargar_tablas(cristal)?;
        println!("  5. límites de memoria, tabla LLT, motores de TX/RX");
        for r in [
            TXPKTBUF_BCNQ_BDNY,
            TXPKTBUF_MGQ_BDNY,
            TXPKTBUF_WMAC_LBK_BF_HD,
            TRXFF_BNDY,
            TDECTRL + 1,
        ] {
            self.escribir8(r, 0xa9 + 1)?;
        }
        self.escribir8(PBP, 0x11)?; // páginas de 128 bytes para RX y TX
        self.armar_llt()?;
        // Ahora sí, MAC_TX y MAC_RX (ver encender) y dos ajustes que hace el kernel acá.
        self.cambiar16(CR, 0, CR_MAC_TX | CR_MAC_RX)?;
        self.cambiar32(TXDMA_OFFSET_CHK, 0, 1 << 9)?;
        self.escribir8(EARLY_MODE_CONTROL + 3, 0x01)?;
        println!("  6. recepción: estado del PHY, filtro, sin juntar tramas");
        // 4 × 8 = 32 bytes de estado del PHY con cada trama.
        self.escribir8(RX_DRVINFO_SZ, 4)?;
        // Interrupciones como el kernel; llegan por el bulk IN como "reportes" (rpt_sel = 3).
        self.escribir32(HISR0, 0xffff_ffff)?;
        self.escribir32(HIMR0, (1 << 29) | (1 << 26) | (1 << 8) | (1 << 9))?;
        self.escribir32(HIMR1, 0x0f00)?;
        self.cambiar8(USB_SPECIAL_OPTION, 0, USB_INT_POR_BULK)?;
        self.poner_filtro()?;
        // Que el reloj del chip no se ajuste con los beacons: así cuenta tiempo "puro". Y "sin
        // enlace" en el puerto 0, para que nunca mande beacons propios.
        self.escribir16(BEACON_CTRL, BEACON_NO_AJUSTAR_TSF)?;
        self.cambiar8(MSR, 0x03, 0)?;
        // Una trama por transferencia (más simple de leer; el kernel también lo hace así).
        self.cambiar8(USB_SPECIAL_OPTION, USB_JUNTAR, 0)?;
        self.cambiar8(TRXDMA_CTRL, TRXDMA_RX_JUNTAR, 0)?;
        // Prender los bloques CCK (802.11b) y OFDM (802.11g/n).
        self.cambiar32(FPGA0_RF_MODE, 0, RF_MODE_CCK_OFDM)?;
        // Vaciar la tabla de claves (bit 31 "hacelo", bit 30 "borrar todo").
        self.escribir32(CAM_CMD, (1 << 31) | (1 << 30))?;
        // Nuestra MAC: 00:00:00:00:00:00. El chip contesta ACK sólo a tramas dirigidas a su MAC;
        // a esta no le escribe nadie, así que nunca contesta nada.
        self.escribir32(MACID, 0)?;
        self.escribir16(MACID + 4, 0)?;
        // El 8051 maneja la llave de antena; GPIO como el kernel.
        self.cambiar8(LEDCFG2, 0, LEDCFG2_DPDT)?;
        self.cambiar8(GPIO_MUXCFG, 1 << 5, 0)?;
        println!("  7. 20 MHz y calibración del oscilador");
        self.cambiar8(BW_OPMODE, 0, BW_OPMODE_20MHZ)?;
        self.cambiar32(FPGA0_RF_MODE, RF_MODE_40MHZ, 0)?;
        self.cambiar32(FPGA1_RF_MODE, RF_MODE_40MHZ, 0)?;
        self.calibrar_lc()?;
        self.escribir8(USB_HRPWM, 0)?;
        println!("  8. radio prendida sólo para recibir, canal {canal}");
        self.prender_recepcion()?;
        self.rf_canal.set(None); // leerlo de la radio esta vez
        self.poner_canal(canal)?;
        println!(
            "  registro 0x18 de la radio: {:#07x} (leído {:#07x})",
            self.rf_canal.get().unwrap_or(0),
            self.rf_leer(RF_CANAL)?
        );
        match self.asegurar_reloj()? {
            Some(true) => println!("  reloj del chip (TSF): anda"),
            Some(false) => println!("  reloj del chip (TSF): no contaba; lo prendí con la función de beacon"),
            None => println!("  ¡ojo! el reloj del chip no anda: no voy a saber a qué canal es cada trama al saltar"),
        }
        Ok(estaba)
    }

    /// ¿Cuenta el reloj TSF? En los chips de Realtek el TSF puede necesitar la "función de
    /// beacon" (bit 3 de 0x550) para contar; el kernel la prende cuando hay una interfaz de
    /// estación, pero en modo monitor no. Con MSR en "sin enlace" y las colas de transmisión
    /// frenadas, prenderla no hace transmitir nada. Devuelve Some(true) si ya andaba,
    /// Some(false) si hubo que prenderlo, None si no anda.
    pub fn asegurar_reloj(&self) -> io::Result<Option<bool>> {
        let avanza = || -> io::Result<bool> {
            let antes = self.reloj()?;
            sleep(Duration::from_millis(5));
            Ok(self.reloj()? != antes)
        };
        if avanza()? {
            return Ok(Some(true));
        }
        self.cambiar8(BEACON_CTRL, 0, BEACON_FUNCION)?;
        Ok(avanza()?.then_some(false))
    }

    /// El filtro de recepción (docs/NOTAS.md §6): aceptar todo.
    fn poner_filtro(&self) -> io::Result<()> {
        self.escribir32(RCR, RCR_ESCUCHAR_TODO)?;
        self.escribir32(MAR, 0xffff_ffff)?;
        self.escribir32(MAR + 4, 0xffff_ffff)?;
        for r in [RXFLTMAP0, RXFLTMAP1, RXFLTMAP2] {
            self.escribir16(r, 0xffff)?;
        }
        Ok(())
    }

    /// Lo que hace rtl8xxxu al levantar la interfaz (enable_rf + start), pero sin camino de
    /// transmisión en el OFDM y con todas las colas de TX frenadas.
    fn prender_recepcion(&self) -> io::Result<()> {
        self.escribir8(RF_CTRL, RF_PRENDIDA)?;
        self.cambiar32(OFDM0_TRX_PATH, 0xff, OFDM_SOLO_RX_A)?;
        self.escribir8(TXPAUSE, 0xff)?;
        // La ganancia inicial con la que espera cada trama (IGI). El kernel pone 0x1e.
        self.cambiar32(OFDM0_AGC_CORE1, IGI_MASCARA, 0x1e)
    }

    /// Cambia de canal: sólo se toca el registro 0x18 de la radio (bits 9:0 canal, 11:10 ancho).
    /// Devuelve el reloj del chip (TSF) leído justo antes de la escritura que cambia el canal:
    /// toda trama que haya empezado a llegar antes de ese momento es del canal viejo.
    ///
    /// El kernel lee el registro cada vez; acá se lee una sola (al arrancar) y después se usa
    /// el último valor escrito: nadie más lo toca. Así un salto son 2 control transfers (leer
    /// el reloj y escribir la radio) en vez de 8.
    pub fn poner_canal(&self, canal: u8) -> io::Result<u32> {
        if !(1..=14).contains(&canal) {
            return Err(error(format!("canal {canal}: en 2,4 GHz van del 1 al 14")));
        }
        let v = match self.rf_canal.get() {
            Some(v) => v,
            None => self.rf_leer(RF_CANAL)?,
        };
        let nuevo = (v & !(RF_CANAL_MASCARA | RF_ANCHO_MASCARA)) | canal as u32 | RF_ANCHO_20MHZ;
        let antes = self.reloj()?;
        self.rf_escribir(RF_CANAL, nuevo)?;
        self.rf_canal.set(Some(nuevo));
        Ok(antes)
    }

    /// Los 32 bits de abajo del reloj del chip (µs): se comparan con el `tsf` de cada trama.
    pub fn reloj(&self) -> io::Result<u32> {
        self.leer32(TSFTR)
    }

    /// Lee y borra los avisos de "se llenó la memoria de recepción" y "error de recepción".
    pub fn desbordes(&self) -> io::Result<(bool, bool)> {
        let v = self.leer32(HISR1)?;
        let marcados = v & (HISR1_RX_DESBORDE | HISR1_RX_ERROR);
        if marcados != 0 {
            self.escribir32(HISR1, marcados)?; // se borran escribiendo 1
        }
        Ok((v & HISR1_RX_DESBORDE != 0, v & HISR1_RX_ERROR != 0))
    }

    // -----------------------------------------------------------------------------------------
    // Apagado (rtl8188eu_power_off): lo contrario del encendido, para devolverla como la tomamos.
    // -----------------------------------------------------------------------------------------

    pub fn apagar(&self) -> io::Result<()> {
        // Vaciar: colas de TX frenadas y esperar a que el DMA de RX quede quieto.
        self.escribir8(TXPAUSE, 0xff)?;
        self.cambiar32(RXPKT_NUM, 0, 1 << 18)?;
        self.esperar32(RXPKT_NUM, 100, Duration::ZERO, |v| v & (1 << 17) != 0)?;
        self.escribir16(RQPN_NPQ, 0)?;
        self.escribir32(RQPN, 0x8000_0000)?;
        sleep(Duration::from_millis(2));
        self.cambiar8(TX_REPORT_CTRL, 1 << 1, 0)?;
        // Radio apagada.
        self.escribir8(RF_CTRL, 0)?;
        // activo -> bajo consumo: frenar todo, baseband en reset, MAC_TX/RX apagados.
        self.escribir8(TXPAUSE, 0x7f)?;
        self.esperar32(SCH_TX_CMD, 100, Duration::ZERO, |v| v == 0)?;
        self.cambiar8(SYS_FUNC, FUNC_BBRSTB as u8, 0)?;
        sleep(Duration::from_micros(2));
        let cr = self.leer16(CR)?;
        self.escribir16(CR, (cr | 0xff) & !(CR_MAC_TX | CR_MAC_RX | (1 << 9)))?;
        self.cambiar8(DUAL_TSF_RST, 0, 1 << 5)?;
        // Frenar el firmware: se le pide que se reinicie solo; si no, se apaga el 8051.
        if self.leer8(MCU_FW_DL)? as u32 & FW_EN_RAM != 0 {
            self.escribir8(HMTFR + 3, 0x20)?;
            let mut solo = false;
            for _ in 0..100 {
                if self.leer16(SYS_FUNC)? & FUNC_CPU == 0 {
                    solo = true;
                    break;
                }
                sleep(Duration::from_micros(50));
            }
            if !solo {
                self.cambiar16(SYS_FUNC, FUNC_CPU, 0)?;
            }
        }
        self.cambiar16(SYS_FUNC, FUNC_CPU, 0)?;
        self.escribir8(MCU_FW_DL, 0)?;
        self.cambiar8(K32_CTRL, 1, 0)?;
        // activo -> emulación -> apagado.
        self.cambiar8(RF_CTRL, 1, 0)?;
        self.cambiar8(LPLDO_CTRL, 0, 1 << 4)?;
        self.cambiar32(AFE_XTAL_CTRL, 0, 1 << 23)?;
        self.cambiar16(APS_FSMCO, FSMCO_PCIE as u16, FSMCO_HW_SUSPEND as u16)?;
        self.escribir8(APS_FSMCO + 3, 0)?;
        self.cambiar8(GPIO_MUXCFG + 1, 1 << 4, 0)?;
        self.cambiar8(0xfe10, 0, 1 << 4)?; // permitir suspender el USB
                                           // Reiniciar el "IO wrapper" del 8051 y dejar los GPIO como los deja el kernel.
        self.cambiar8(RSV_CTRL + 1, 1 << 3, 0)?;
        self.cambiar8(RSV_CTRL + 1, 0, 1 << 3)?;
        let v = self.leer8(GPIO_PIN_CTRL)?;
        self.escribir8(GPIO_PIN_CTRL + 1, v)?;
        self.escribir8(GPIO_PIN_CTRL + 2, 0xff)?;
        let v = self.leer8(GPIO_IO_SEL)?;
        self.escribir8(GPIO_IO_SEL, v << 4)?;
        let v = self.leer8(GPIO_IO_SEL + 1)?;
        self.escribir8(GPIO_IO_SEL + 1, v | 0x0f)?;
        self.escribir32(PAD_CTRL1, 0x0008_0808)?;
        self.escribir8(RSV_CTRL, 0)?;
        self.escribir32(GPIO_MUXCFG, 0)
    }
}

/// Red de seguridad: si el programa termina sin llamar a `devolver` (un error inesperado, un
/// pánico porque se cortó la salida), igual se apaga la antena y vuelve al kernel. Así nunca
/// queda la radio prendida y sin driver.
impl Drop for Antena {
    fn drop(&mut self) {
        if !self.devuelta {
            decir("(devuelvo la antena antes de salir)");
            let _ = self.soltar();
            self.devuelta = true;
        }
    }
}

/// Lista la configuración USB de la antena, sin tocar nada.
pub fn mostrar_descriptores() -> io::Result<()> {
    let lista = usb::buscar(&ids_buscados()?)?;
    if lista.is_empty() {
        println!("no hay ninguna antena 2357:010c enchufada");
    }
    for e in &lista {
        let d = Dispositivo::abrir(e)?;
        let activa = d.configuracion_activa()?;
        println!(
            "bus {} dispositivo {}: configuración activa {activa}",
            e.bus, e.numero
        );
        for c in d.descriptores()? {
            println!("  configuración {}", c.valor);
            for i in &c.interfaces {
                let carpeta = usb::carpeta_interfaz(&e.sysfs, c.valor, i.numero);
                println!(
                    "    interfaz {} alt {}: clase {:#04x} {}; driver: {}; red: {}",
                    i.numero,
                    i.alternativa,
                    i.clase,
                    usb::clase_texto(i.clase),
                    usb::driver_de(&carpeta).unwrap_or_else(|| "ninguno".into()),
                    usb::interfaces_de_red(&carpeta).join(", ")
                );
                for ep in &i.endpoints {
                    println!(
                        "      endpoint {:#04x} {} {} ({} bytes por paquete)",
                        ep.direccion,
                        if ep.es_entrada() { "IN " } else { "OUT" },
                        ep.tipo_texto(),
                        ep.paquete_max
                    );
                }
            }
        }
    }
    Ok(())
}
