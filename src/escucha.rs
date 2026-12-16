// SPDX-License-Identifier: GPL-2.0-only
//! Recibir tramas: el bucle principal. Salta de canal, recibe por USB, cuenta, muestra, y entrega
//! cada trama a quien la quiera (un `.pcap`, la interfaz de red `rtlmon0`, el panel).

use crate::chip::Antena;
use crate::comandos::presentar;
use crate::firmware::Firmware;
use crate::ieee80211::{self, mac_texto, motivo_texto, Tipo, Trama};
use crate::opciones::{Modo, Opciones};
use crate::panel::{self, Panel};
use crate::plan::{atender, Orden, Plan, Sintonia, ORDENES};
use crate::rx::{self, Descriptor, EstadoPhy, Pieza};
use crate::usb::{ColaBulk, Cosecha};
use crate::{atrapar_senales, medidores, monitor, pcap, senal, TERMINAR};
use std::io;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct Estadisticas {
    pub transferencias: u64,
    pub tramas: u64,
    pub por_tipo: [u64; 4],
    pub por_canal: [u64; 15],
    pub crc_mal_chip: u64,
    pub crc_mal_cuenta: u64,
    /// El chip y nuestra cuenta del CRC no coinciden.
    pub desacuerdos: u64,
    pub reportes: [u64; 4],
    pub rotas: u64,
    pub sobrantes: u64,
    pub errores_usb: u64,
    pub tasas_imposibles: u64,
    pub desbordes: u64,
    pub saltos: u64,
    pub ms_saltando: f64,
    /// Tramas que llegaron después de un salto pero empezaron en el canal anterior: el kernel
    /// les pondría el canal nuevo.
    pub del_anterior: u64,
    /// Tramas CCK sanas con la señal marcada como dudosa (llegaron saturadas, docs/NOTAS.md §9).
    pub senales_dudosas: u64,
}

impl Estadisticas {
    pub fn texto(&self, segundos: f64) -> String {
        let canales: Vec<String> = (1..15)
            .filter(|&c| self.por_canal[c] > 0)
            .map(|c| format!("{c}:{}", self.por_canal[c]))
            .collect();
        format!(
            "{} tramas en {:.0} s ({:.0}/s): gestión {}, control {}, datos {}; CRC mal: {} (chip) / {} (cuenta), \
             desacuerdos {}; tasas imposibles {}; reportes del firmware {:?}; transferencias {} (rotas {}, bytes sobrantes {}); \
             errores USB {}; desbordes {}; saltos {} ({:.1} ms c/u), tramas del canal anterior {}; señales dudosas {}; por canal [{}]",
            self.tramas,
            segundos,
            self.tramas as f64 / segundos.max(0.001),
            self.por_tipo[0],
            self.por_tipo[1],
            self.por_tipo[2],
            self.crc_mal_chip,
            self.crc_mal_cuenta,
            self.desacuerdos,
            self.tasas_imposibles,
            &self.reportes[1..],
            self.transferencias,
            self.rotas,
            self.sobrantes,
            self.errores_usb,
            self.desbordes,
            self.saltos,
            self.ms_saltando / self.saltos.max(1) as f64,
            self.del_anterior,
            self.senales_dudosas,
            canales.join(" ")
        )
    }
}

/// El estado mientras se escucha.
pub struct Escucha<'a> {
    pub op: &'a Opciones,
    pub est: Estadisticas,
    pub pcap: Option<pcap::Pcap>,
    /// La interfaz de red en modo monitor (comando `interfaz`).
    pub vivo: Option<monitor::Monitor>,
    /// Lo que se va juntando para el panel web.
    pub panel: Option<panel::Datos>,
    pub diag: senal::Diagnostico,
    /// Para extender el reloj de 32 bits a 64 (cuenta las vueltas, cada ~71 minutos).
    pub tsf_alto: u64,
    pub tsf_ultimo: u32,
    pub crudas_mostradas: usize,
}

pub fn hex(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

impl<'a> Escucha<'a> {
    pub fn nueva(
        op: &'a Opciones,
        vivo: Option<monitor::Monitor>,
        panel: Option<panel::Datos>,
    ) -> io::Result<Escucha<'a>> {
        Ok(Escucha {
            op,
            est: Estadisticas::default(),
            pcap: op.pcap.as_deref().map(pcap::Pcap::crear).transpose()?,
            vivo,
            panel,
            diag: senal::Diagnostico::default(),
            tsf_alto: 0,
            tsf_ultimo: 0,
            crudas_mostradas: 0,
        })
    }

    /// El resumen de lo escuchado, con lo de la interfaz si hay.
    pub fn resumen(&self, segundos: f64) -> String {
        let mut s = self.est.texto(segundos);
        if let Some(m) = &self.vivo {
            s += &format!(
                "; {}: entregadas {}, sin entregar {}, pedidos de transmitir tirados {}",
                m.nombre, m.entregadas, m.sin_entregar, m.tirados
            );
        }
        s
    }

    /// `del_anterior`: empezó a llegar antes del último salto (se le puso el canal anterior).
    pub fn procesar(&mut self, p: Pieza, canal: u8, del_anterior: bool) {
        if self.op.crudo && self.crudas_mostradas < 40 {
            self.crudas_mostradas += 1;
            println!("  [crudo] descriptor {}", hex(&p.d_crudo()));
            if let Some(phy) = p.phy {
                println!("  [crudo] estado PHY {}", hex(phy));
            }
        }
        if p.d.reporte != 0 {
            // No es una trama del aire: es un reporte del firmware (1-2: de transmisión, que no
            // hacemos; 3: un aviso de interrupción).
            self.est.reportes[p.d.reporte as usize] += 1;
            if self.op.crudo {
                println!(
                    "  reporte {} del firmware: {}",
                    p.d.reporte,
                    hex(&p.datos[..p.datos.len().min(32)])
                );
            }
            return;
        }
        let d = p.d;
        self.est.tramas += 1;
        self.est.por_canal[canal as usize] += 1;
        self.est.del_anterior += del_anterior as u64;
        let cuenta_bien = rx::fcs_bien(p.datos);
        if d.crc_malo {
            self.est.crc_mal_chip += 1;
        }
        if !cuenta_bien {
            self.est.crc_mal_cuenta += 1;
        }
        if cuenta_bien == d.crc_malo {
            self.est.desacuerdos += 1;
        }
        if d.tasa_imposible() {
            self.est.tasas_imposibles += 1;
        }
        let phy = p.phy.and_then(EstadoPhy::desarmar);
        let dbm = phy.as_ref().map(|f| rx::senal(&d, f));
        // Una CCK que llegó saturada: la "señal" sale 20 dB o más por debajo de la real.
        let dudosa = phy.as_ref().is_some_and(|f| !rx::senal_confiable(&d, f));
        if dudosa && cuenta_bien && !d.crc_malo {
            self.est.senales_dudosas += 1;
        }
        // Extender el reloj a 64 bits: si salta para atrás más de media vuelta, dio la vuelta.
        if d.tsf < self.tsf_ultimo && self.tsf_ultimo - d.tsf > 1 << 31 {
            self.tsf_alto += 1 << 32;
        }
        self.tsf_ultimo = d.tsf;
        if self.pcap.is_some() || self.vivo.is_some() {
            let anotacion = pcap::Anotacion {
                tsf: self.tsf_alto | d.tsf as u64,
                canal,
                // Como debería hacer el kernel: si no se sabe, no se anota.
                senal_dbm: dbm.filter(|_| !dudosa).map(|x| x.clamp(-128, 127) as i8),
                tasa_500k: d.tasa_500k(),
                mcs: (d.ht && d.tasa >= 12).then(|| {
                    (
                        d.tasa - 12,
                        d.ancho_40,
                        phy.map(|f| f.guarda_corta).unwrap_or(false),
                    )
                }),
                cck: d.es_cck(),
                preambulo_corto: d.preambulo_corto,
                fcs_mal: d.crc_malo || !cuenta_bien,
            };
            if let Some(pc) = self.pcap.as_mut() {
                if let Err(e) = pc.escribir(&anotacion, p.datos) {
                    eprintln!("no pude escribir el pcap: {e}");
                    self.pcap = None;
                }
            }
            if let Some(m) = self.vivo.as_mut() {
                m.entregar(&pcap::radiotap(&anotacion), p.datos);
            }
        }
        let sin_fcs = &p.datos[..p.datos.len().saturating_sub(4)];
        let trama = Trama::desarmar(sin_fcs);
        if let Some(t) = &trama {
            let i = match t.tipo {
                Tipo::Gestion => 0,
                Tipo::Control => 1,
                Tipo::Datos => 2,
                Tipo::Extension => 3,
            };
            self.est.por_tipo[i] += 1;
            if let Some(d) = self.panel.as_mut().filter(|_| cuenta_bien && !d.crc_malo) {
                let confiable = dbm.filter(|_| !dudosa);
                d.redes.anotar(t, canal, confiable, Instant::now());
            }
            if self.op.modo == Modo::Senal && cuenta_bien && !d.crc_malo {
                if let Some(f) = &phy {
                    self.diag.agregar(&d, f, t, p.datos.len());
                }
            }
        }
        if self.op.modo == Modo::Lista {
            // Con un asterisco, las que se corrigieron al canal anterior.
            let canal_texto = format!("{canal}{}", if del_anterior { "*" } else { "" });
            println!(
                "{}",
                linea(
                    &d,
                    phy.as_ref(),
                    dbm,
                    trama.as_ref(),
                    &canal_texto,
                    cuenta_bien,
                    self.op.crudo
                )
            );
        }
    }
}

impl Pieza<'_> {
    /// Los 24 bytes del descriptor tal cual (para `--crudo`): están justo antes del estado del PHY
    /// o de los datos, pero acá ya están desarmados, así que se vuelven a armar.
    pub fn d_crudo(&self) -> [u8; 24] {
        let d = &self.d;
        let p0 = d.largo as u32
            | ((d.crc_malo as u32) << 14)
            | ((d.icv_malo as u32) << 15)
            | (((d.largo_phy / 8) as u32) << 16)
            | ((d.cifrado as u32) << 20)
            | ((d.relleno as u32) << 24)
            | ((d.con_phy as u32) << 26);
        let p3 = d.tasa as u32
            | ((d.ht as u32) << 6)
            | ((d.preambulo_corto as u32) << 8)
            | ((d.ancho_40 as u32) << 9)
            | ((d.reporte as u32) << 14);
        let mut b = [0u8; 24];
        b[0..4].copy_from_slice(&p0.to_le_bytes());
        b[8..12].copy_from_slice(&((d.cantidad as u32) << 16).to_le_bytes());
        b[12..16].copy_from_slice(&p3.to_le_bytes());
        b[20..24].copy_from_slice(&d.tsf.to_le_bytes());
        b
    }
}

/// Una línea por trama: canal, señal, velocidad, tipo, origen → destino, CRC y lo interesante.
pub fn linea(
    d: &Descriptor,
    phy: Option<&EstadoPhy>,
    dbm: Option<i32>,
    t: Option<&Trama>,
    canal: &str,
    cuenta_bien: bool,
    crudo: bool,
) -> String {
    let dudosa = phy.is_some_and(|f| !rx::senal_confiable(d, f));
    let senal = match dbm {
        Some(x) if dudosa => format!("{x:>4}?dBm"),
        Some(x) => format!("{x:>4} dBm"),
        None => "   ? dBm".into(),
    };
    let crc = match (d.crc_malo, cuenta_bien) {
        (false, true) => "CRC bien",
        (true, false) => "CRC MAL ",
        (false, false) => "CRC MAL (sólo según la cuenta)",
        (true, true) => "CRC bien (el chip dice mal)",
    };
    let mut s = format!("{canal:>3} {senal} {:<5}", d.tasa_texto());
    // Una trama dañada no se puede leer: cualquier byte puede estar cambiado (incluso el tipo y
    // las direcciones). Se muestra como dañada; con --crudo, también lo que "parecía".
    if d.crc_malo || !cuenta_bien {
        s += &format!(" dañada ({} bytes)  {crc}", d.largo);
        if let (true, Some(t)) = (crudo, t) {
            let origen = t
                .origen
                .map(|m| mac_texto(&m))
                .unwrap_or_else(|| "—".into());
            s += &format!("  [parecía {} de {origen}]", t.nombre());
        }
        return s;
    }
    match t {
        Some(t) => {
            let origen = t
                .origen
                .map(|m| mac_texto(&m))
                .unwrap_or_else(|| "        —        ".into());
            s += &format!(
                " {:<20} {origen} → {}  {crc}",
                t.nombre(),
                mac_texto(&t.destino)
            );
            if t.banderas & ieee80211::BANDERA_REINTENTO != 0 {
                s += " reintento";
            }
            if t.banderas & ieee80211::BANDERA_PROTEGIDA != 0 {
                s += " cifrada";
            }
            if t.tipo == Tipo::Datos {
                if let Some(red) = t.bssid() {
                    s += &format!("  red {}", mac_texto(&red));
                }
            }
            if t.es_beacon_o_respuesta() {
                s += &format!("  \"{}\"", t.ssid().unwrap_or_default());
                if let Some(c) = t.canal_anunciado() {
                    s += &format!(" (canal {c})");
                }
            } else if t.tipo == Tipo::Gestion && t.subtipo == 4 {
                match t.ssid().as_deref() {
                    Some("") | None => s += "  busca cualquier red",
                    Some(n) => s += &format!("  busca \"{n}\""),
                }
            } else if let Some(m) = t.motivo() {
                s += &format!("  motivo {m} ({})", motivo_texto(m));
            }
        }
        None => {
            s += &format!(
                " (trama de {} bytes, muy corta para leerla)  {crc}",
                d.largo
            )
        }
    }
    if d.tasa_imposible() {
        s += "  ¡TASA IMPOSIBLE!";
    }
    if crudo {
        if let Some(n) = t.and_then(|t| t.secuencia) {
            s += &format!("  sec {n}");
        }
        if let Some(f) = phy {
            if d.es_cck() {
                s += &format!(
                    "  [LNA {} VGA {} calidad {}, Realtek {} dBm]",
                    f.lna(),
                    f.vga(),
                    f.potencia_o_calidad,
                    rx::senal_cck_realtek(f)
                );
            } else {
                s += &format!("  [pwdb {} snr {}]", f.potencia_o_calidad, f.snr);
            }
        }
    }
    s
}

/// Antes de saltar: se anota la medición de ocupación si terminó (si no, se descarta).
pub fn antes_de_saltar(ocup: &mut Option<medidores::OcupacionContinua>, antena: &Antena) {
    if let Some(o) = ocup.as_mut() {
        match o.cosechar(antena) {
            Ok(_) => o.abandonar(),
            Err(e) => dejar_de_medir(ocup, e),
        }
    }
}

/// Recién llegado a un canal: se dispara la medición de ocupación.
pub fn despues_de_saltar(
    ocup: &mut Option<medidores::OcupacionContinua>,
    antena: &Antena,
    canal: u8,
) {
    if let Some(o) = ocup.as_mut() {
        if let Err(e) = o.empezar(antena, canal) {
            dejar_de_medir(ocup, e);
        }
    }
}

/// La ocupación es un extra: si falla, se deja de medir y se sigue escuchando.
pub fn dejar_de_medir(ocup: &mut Option<medidores::OcupacionContinua>, e: io::Error) {
    println!("ocupación: falló la medición ({e}); dejo de medirla y sigo escuchando");
    *ocup = None;
}

pub fn escuchar(op: &Opciones) -> io::Result<()> {
    atrapar_senales();
    let fw = Firmware::leer()?;
    println!(
        "firmware {} versión {}.{}",
        fw.origen.display(),
        fw.version,
        fw.subversion
    );
    // El panel, antes de tocar la antena: si el puerto está ocupado, ni se la sacamos al kernel.
    let panel = abrir_panel(op)?;
    let antena = Antena::tomar()?;
    let r = escuchar_con(&antena, &fw, op, panel);
    println!("apagando y devolviendo la antena...");
    let d = antena.devolver();
    r.and(d)
}

/// Crea la interfaz y el socket de control del comando `interfaz` (si no es ése, nada).
pub fn armar_interfaz(
    op: &Opciones,
) -> io::Result<(Option<monitor::Monitor>, Option<monitor::Control>)> {
    if op.modo != Modo::Interfaz {
        return Ok((None, None));
    }
    let m = monitor::Monitor::crear(&op.nombre)?;
    let c = op
        .control
        .as_deref()
        .map(monitor::Control::abrir)
        .transpose()?;
    println!(
        "interfaz {0} lista (802.11 con radiotap, sólo recepción): probá `tcpdump -i {0} -e`",
        m.nombre
    );
    if let Some(c) = &c {
        println!(
            "socket de control {} ({ORDENES}; ver README.md)",
            c.ruta.display()
        );
    }
    Ok((Some(m), c))
}

/// Abre el panel web, si se pidió.
pub fn abrir_panel(op: &Opciones) -> io::Result<Option<Panel>> {
    let panel = op.panel.map(Panel::abrir).transpose()?;
    if let Some(p) = &panel {
        println!("panel: abrí {} en el navegador de esta compu", p.direccion);
    }
    Ok(panel)
}

pub fn escuchar_con(
    antena: &Antena,
    fw: &Firmware,
    op: &Opciones,
    panel: Option<Panel>,
) -> io::Result<()> {
    // Antes de inicializar: si la interfaz no se puede crear, la antena se devuelve. (Y después de
    // tomarla: así el socket de control no puede ser el de otro rtl8188eu que esté corriendo.)
    let (vivo, control) = armar_interfaz(op)?;
    let e = presentar(antena)?;
    println!("inicializando:");
    let inicio = Instant::now();
    let mut plan = Plan::nuevo(op.canales.clone(), op.ms_por_canal);
    let estaba = antena.inicializar(fw, e.cristal, plan.actual())?;
    println!(
        "lista en {} ms{}",
        inicio.elapsed().as_millis(),
        if estaba {
            " (el MAC ya estaba prendido)"
        } else {
            ""
        }
    );

    let datos = match &panel {
        Some(_) => {
            let c = antena.identificar()?;
            let equipo = format!(
                "RTL8188E rev. {} ({}), firmware {}.{}",
                c.version_letra(),
                c.fabrica,
                fw.version,
                fw.subversion
            );
            Some(panel::Datos::nuevos("antena", equipo))
        }
        None => None,
    };
    let mut esc = Escucha::nueva(op, vivo, datos)?;
    // 16 pedidos de 16 KB esperando a la vez (una trama entra de sobra en 16 KB).
    let mut cola = ColaBulk::nueva(antena.usb(), antena.ep_entrada, 16, 16 * 1024)?;

    let mut sin = Sintonia {
        canal: plan.actual(),
        previo: plan.actual(),
        tsf_cambio: antena.reloj()?,
    };
    // Como interfaz o con el panel, además se mide la ocupación de cada canal mientras se escucha.
    let mut ocup = None;
    if op.modo == Modo::Interfaz || panel.is_some() {
        let mut o = medidores::OcupacionContinua::nueva(antena, plan.por_canal)?;
        o.empezar(antena, sin.canal)?;
        ocup = Some(o);
    }
    let empezo = Instant::now();
    let fin = op.segundos.map(|s| empezo + Duration::from_secs(s));
    let mut proximo_salto = empezo + plan.por_canal;
    let para_siempre = matches!(op.modo, Modo::Interfaz | Modo::Panel);
    let cada = Duration::from_secs(if para_siempre { 60 } else { 10 });
    let mut proximo_resumen = empezo + cada;
    let mut ultima_trama = Instant::now();
    match op.modo {
        Modo::Senal => println!("midiendo la señal en el canal {}...", plan.actual()),
        _ => println!("escuchando: {}", plan.texto()),
    }
    println!("(Ctrl+C para terminar)");
    if op.modo == Modo::Lista {
        println!(
            "can  señal    tasa  tipo                 origen            → destino            CRC"
        );
    }

    while !TERMINAR.load(Relaxed) {
        let ahora = Instant::now();
        if fin.is_some_and(|f| ahora >= f) {
            break;
        }
        if plan.salta() && ahora >= proximo_salto {
            let nuevo = plan.avanzar();
            antes_de_saltar(&mut ocup, antena);
            sin.cambiar(antena, nuevo, &mut esc.est)?;
            despues_de_saltar(&mut ocup, antena, sin.canal);
            proximo_salto = ahora + plan.por_canal;
        } else if !plan.salta() {
            // En un solo canal: una medición atrás de la otra.
            if let Some(o) = ocup.as_mut() {
                // (Si no hay ninguna en curso, se acaba de cambiar el tiempo por canal.)
                let r = o
                    .cosechar(antena)
                    .and_then(|lista| match lista || !o.midiendo() {
                        true => o.empezar(antena, sin.canal),
                        false => Ok(()),
                    });
                if let Err(e) = r {
                    dejar_de_medir(&mut ocup, e);
                }
            }
        }
        let estadia = plan.por_canal;
        let mut cambio = false;
        if let Some(ctl) = &control {
            let mut consulta = |orden: &Orden, p: &Plan| match orden {
                Orden::Ocupacion => match ocup.as_mut() {
                    Some(o) => format!("ok: {}", o.tomar_ventana()),
                    None => "error: la ocupación no se está midiendo".to_string(),
                },
                _ => format!(
                    "en el canal {}; {}; {}",
                    sin.canal,
                    p.texto(),
                    esc.resumen(empezo.elapsed().as_secs_f64())
                ),
            };
            cambio = atender(ctl, &mut plan, &mut consulta);
        }
        if let Some(p) = &panel {
            while let Some(orden) = p.pedido() {
                plan.ordenes += 1;
                cambio |= plan.aplicar(orden);
            }
            if esc.panel.as_ref().is_some_and(|d| d.toca(ahora)) {
                let medida = ocup.as_ref().map(|o| o.recientes()).unwrap_or_default();
                panel::actualizar(p, &mut esc, &plan, sin.canal, &medida, ahora);
            }
        }
        if plan.por_canal != estadia {
            if let Some(o) = ocup.as_mut() {
                if let Err(e) = o.ajustar(antena, plan.por_canal) {
                    dejar_de_medir(&mut ocup, e);
                }
            }
        }
        if cambio {
            antes_de_saltar(&mut ocup, antena);
            sin.cambiar(antena, plan.actual(), &mut esc.est)?;
            despues_de_saltar(&mut ocup, antena, sin.canal);
            proximo_salto = Instant::now() + plan.por_canal;
        }
        if let Some(m) = esc.vivo.as_mut() {
            m.tirar_lo_que_manden();
        }
        if ahora >= proximo_resumen {
            proximo_resumen = ahora + cada;
            let (desborde, _) = antena.desbordes()?;
            esc.est.desbordes += desborde as u64;
            if op.modo != Modo::Lista {
                let ordenes = control
                    .as_ref()
                    .map(|_| format!("; órdenes {}", plan.ordenes));
                let ocupacion = ocup.as_ref().map(|o| {
                    format!(
                        "; ocupación [{}] ({} sin terminar)",
                        o.texto_total(),
                        o.perdidas
                    )
                });
                println!(
                    "{}{}{}",
                    esc.resumen(empezo.elapsed().as_secs_f64()),
                    ordenes.unwrap_or_default(),
                    ocupacion.unwrap_or_default()
                );
            }
            if ultima_trama.elapsed() > Duration::from_secs(30) {
                println!("¡hace más de 30 s que no llega nada!");
            }
        }
        // Como interfaz se corre para siempre: si no llega nada en mucho tiempo, la antena se
        // trabó (o la desenchufaron, o no hay WiFi). Se sale con error para que el que la
        // corre (systemd) la vuelva a empezar de cero.
        if op.sin_tramas > 0 && ultima_trama.elapsed() > Duration::from_secs(op.sin_tramas) {
            return Err(io::Error::other(format!(
                "no llega nada hace {} s: la antena se trabó o no hay WiFi en {}",
                op.sin_tramas,
                plan.texto()
            )));
        }
        let espera = if plan.salta() {
            proximo_salto
                .saturating_duration_since(ahora)
                .min(Duration::from_millis(100))
        } else {
            Duration::from_millis(100)
        };
        match cola.esperar(espera.as_millis() as i32)? {
            Cosecha::Nada => {}
            Cosecha::Error { errno, pasajero } => {
                esc.est.errores_usb += 1;
                if !pasajero {
                    eprintln!("bulk IN: error {errno}; quedan {} pedidos", cola.en_vuelo());
                    if cola.en_vuelo() == 0 {
                        return Err(io::Error::other(
                            "se cayeron todos los pedidos de recepción",
                        ));
                    }
                }
            }
            Cosecha::Datos { indice, largo } => {
                esc.est.transferencias += 1;
                if largo > 0 {
                    ultima_trama = Instant::now();
                    let datos = cola.datos(indice, largo);
                    let r = rx::desarmar(datos, |p| {
                        // ¿Empezó a llegar antes del último cambio de canal?
                        let (c, anterior) = sin.de_la_trama(p.d.tsf);
                        esc.procesar(p, c, anterior)
                    });
                    esc.est.rotas += r.roto as u64;
                    esc.est.sobrantes += r.sobrantes as u64;
                }
                cola.reenviar(indice)?;
            }
        }
    }
    drop(cola);
    let segundos = empezo.elapsed().as_secs_f64();
    let ordenes = control
        .as_ref()
        .map(|_| format!("; órdenes {}", plan.ordenes));
    println!("\n{}{}", esc.resumen(segundos), ordenes.unwrap_or_default());
    if let Some(pc) = esc.pcap.take() {
        pc.cerrar()?;
        println!("captura guardada en {}", op.pcap.as_deref().unwrap_or(""));
    }
    if op.modo == Modo::Senal {
        println!("\nseñal por transmisor (\"caídas\" = 20 dB o más por debajo de su mediana):");
        print!("{}", esc.diag.informe(20));
    }
    Ok(())
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn descriptor_crudo_ida_y_vuelta() {
        let b = rx::descriptor(300, 4, 19, true, true, 987_654);
        let d = Descriptor::desarmar(&b).unwrap();
        let p = Pieza {
            d,
            phy: None,
            datos: &[],
        };
        assert_eq!(Descriptor::desarmar(&p.d_crudo()).unwrap(), d);
    }

    #[test]
    fn una_linea_danada() {
        let b = rx::beacon_con_fcs();
        let d = Descriptor::desarmar(&rx::descriptor(b.len(), 4, 0, false, true, 0)).unwrap();
        let t = Trama::desarmar(&b[..b.len() - 4]).unwrap();
        let s = linea(&d, None, Some(-80), Some(&t), "11", false, false);
        assert!(
            s.contains("dañada (") && s.contains("CRC MAL") && !s.contains("beacon"),
            "{s}"
        );
        let s = linea(&d, None, Some(-80), Some(&t), "11", false, true);
        assert!(s.contains("[parecía beacon de 02:00:00:11:22:33]"), "{s}");
    }

    #[test]
    fn una_linea() {
        let b = rx::beacon_con_fcs();
        let d = Descriptor::desarmar(&rx::descriptor(b.len(), 4, 0, false, false, 0)).unwrap();
        let t = Trama::desarmar(&b[..b.len() - 4]).unwrap();
        let s = linea(&d, None, Some(-23), Some(&t), "11", true, false);
        assert!(s.contains("beacon"), "{s}");
        assert!(s.contains("02:00:00:11:22:33 → ff:ff:ff:ff:ff:ff"), "{s}");
        assert!(s.contains("CRC bien"), "{s}");
        assert!(s.contains("\"casa\" (canal 11)"), "{s}");
        assert!(s.contains("-23 dBm"), "{s}");
    }
}
