// SPDX-License-Identifier: GPL-2.0-only
//! El panel de control: una página web que sirve este mismo programa, sólo para esta compu
//! (`http://127.0.0.1:8188`). Muestra qué se está escuchando y deja cambiar los canales.
//!
//! Hay dos mundos que no se tienen que frenar entre sí. El bucle de la radio (`escucha.rs`) no
//! puede esperar a nadie: si se demora, se pierden tramas. Y un navegador puede tardar lo que
//! quiera. Por eso el bucle sólo deja una "foto" en JSON una vez por segundo, y un hilo aparte
//! contesta los pedidos con la última. Al revés, los cambios de canal entran por una cola.
//!
//! El programa corre como root (lo necesita para hablar con la antena), así que el panel es
//! desconfiado: escucha sólo en 127.0.0.1; rechaza pedidos con otro `Host` (una página de
//! internet podría hacer que su nombre apunte a 127.0.0.1); los cambios piden un encabezado que
//! otra página no puede mandar sin permiso; y lo único que se puede pedir es un cambio de canales
//! o de tiempo. Los nombres de las redes los inventa cualquiera: se escapan acá, y la página los
//! escribe como texto, nunca como HTML.

use crate::escucha::{Escucha, Estadisticas};
use crate::plan::{leer_orden, Orden, Plan};
use crate::redes::Redes;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PUERTO: u16 = 8188;
const PAGINA: &str = include_str!("panel.html");
/// Cuántos segundos de "tramas por segundo" se guardan para el gráfico.
const HISTORIA: usize = 120;
const LARGO_PEDIDO: usize = 8 * 1024;
const CONEXIONES: usize = 32;

pub struct Panel {
    foto: Arc<Mutex<String>>,
    ordenes: Receiver<Orden>,
    pub direccion: String,
}

impl Panel {
    /// Abre el puerto y arranca el hilo que contesta.
    pub fn abrir(puerto: u16) -> io::Result<Panel> {
        let oyente = TcpListener::bind(("127.0.0.1", puerto)).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!(
                    "no pude abrir el puerto {puerto} para el panel: {e} (probá con otro: --puerto N)"
                ),
            )
        })?;
        let puerto = oyente.local_addr()?.port();
        let foto = Arc::new(Mutex::new("null".to_string()));
        let (mandar, ordenes) = channel();
        let copia = foto.clone();
        std::thread::Builder::new()
            .name("panel".into())
            .spawn(move || atender_conexiones(oyente, puerto, copia, mandar))?;
        Ok(Panel {
            foto,
            ordenes,
            direccion: format!("http://127.0.0.1:{puerto}"),
        })
    }

    /// Deja la foto nueva para los próximos pedidos.
    pub fn publicar(&self, json: String) {
        if let Ok(mut f) = self.foto.lock() {
            *f = json;
        }
    }

    /// El próximo cambio pedido desde la página, si hay.
    pub fn pedido(&self) -> Option<Orden> {
        self.ordenes.try_recv().ok()
    }
}

// ---------------------------------------------------------------------------------------------
// Lo que se muestra
// ---------------------------------------------------------------------------------------------

/// Lo que hay que ir juntando para el panel (sin panel no hace falta).
pub struct Datos {
    pub redes: Redes,
    /// "antena" o "demo".
    modo: &'static str,
    /// Qué chip y qué firmware, para el encabezado.
    equipo: String,
    empezo: Instant,
    por_segundo: VecDeque<u64>,
    tramas_antes: u64,
    proxima: Instant,
}

impl Datos {
    pub fn nuevos(modo: &'static str, equipo: String) -> Datos {
        let ahora = Instant::now();
        Datos {
            redes: Redes::default(),
            modo,
            equipo,
            empezo: ahora,
            por_segundo: VecDeque::new(),
            tramas_antes: 0,
            proxima: ahora + Duration::from_secs(1),
        }
    }

    /// Ya pasó el segundo: hay que sacar otra foto.
    pub fn toca(&self, ahora: Instant) -> bool {
        ahora >= self.proxima
    }
}

/// Una vez por segundo (ver `Datos::toca`): anota cuántas tramas entraron y publica la foto.
pub fn actualizar(
    panel: &Panel,
    esc: &mut Escucha,
    plan: &Plan,
    canal: u8,
    ocupacion: &[(u8, f64)],
    ahora: Instant,
) {
    let Some(d) = esc.panel.as_mut() else {
        return;
    };
    d.proxima = ahora + Duration::from_secs(1);
    if d.por_segundo.len() >= HISTORIA {
        d.por_segundo.pop_front();
    }
    d.por_segundo.push_back(esc.est.tramas - d.tramas_antes);
    d.tramas_antes = esc.est.tramas;
    panel.publicar(foto(d, &esc.est, plan, canal, ocupacion, ahora));
}

fn foto(
    d: &mut Datos,
    e: &Estadisticas,
    plan: &Plan,
    canal: u8,
    ocupacion: &[(u8, f64)],
    ahora: Instant,
) -> String {
    let lista =
        |v: &mut dyn Iterator<Item = String>| format!("[{}]", v.collect::<Vec<_>>().join(","));
    let mut canales = plan.canales.clone();
    canales.sort_unstable();
    canales.dedup();
    // Sólo los canales que se están recorriendo: de los otros quedaría un dato viejo.
    let ocupacion = lista(
        &mut ocupacion
            .iter()
            .filter(|(c, _)| canales.contains(c))
            .map(|(c, p)| format!("[{c},{p:.1}]")),
    );
    format!(
        "{{\"version\":\"{}\",\"modo\":\"{}\",\"equipo\":{},\"segundos\":{},\"canal\":{canal},\"canales\":{},\"ms\":{},\
         \"tramas\":{},\"gestion\":{},\"control\":{},\"datos\":{},\"crc_mal\":{},\"errores_usb\":{},\"desbordes\":{},\
         \"dudosas\":{},\"salto_ms\":{:.2},\"por_segundo\":{},\"ocupacion\":{ocupacion},\"redes\":{}}}",
        env!("CARGO_PKG_VERSION"),
        d.modo,
        json_texto(&d.equipo),
        ahora.duration_since(d.empezo).as_secs(),
        lista(&mut canales.iter().map(|c| c.to_string())),
        plan.por_canal.as_millis(),
        e.tramas,
        e.por_tipo[0],
        e.por_tipo[1],
        e.por_tipo[2],
        e.crc_mal_cuenta,
        e.errores_usb,
        e.desbordes,
        e.senales_dudosas,
        e.ms_saltando / e.saltos.max(1) as f64,
        lista(&mut d.por_segundo.iter().map(|n| n.to_string())),
        d.redes.json(ahora),
    )
}

/// Un texto como cadena de JSON. Escapa también `<`, `>` y `&`: los nombres de red vienen del aire
/// y los puede haber elegido cualquiera.
pub fn json_texto(s: &str) -> String {
    let mut r = String::with_capacity(s.len() + 2);
    r.push('"');
    for c in s.chars() {
        match c {
            '"' => r.push_str("\\\""),
            '\\' => r.push_str("\\\\"),
            '<' | '>' | '&' | '\u{2028}' | '\u{2029}' => {
                r.push_str(&format!("\\u{:04x}", c as u32))
            }
            c if c.is_control() => r.push_str(&format!("\\u{:04x}", c as u32)),
            c => r.push(c),
        }
    }
    r.push('"');
    r
}

// ---------------------------------------------------------------------------------------------
// HTTP, lo justo
// ---------------------------------------------------------------------------------------------

fn atender_conexiones(
    oyente: TcpListener,
    puerto: u16,
    foto: Arc<Mutex<String>>,
    mandar: Sender<Orden>,
) {
    let abiertas = Arc::new(AtomicUsize::new(0));
    for conexion in oyente.incoming().flatten() {
        // Un hilo por conexión: los navegadores abren conexiones de más y las dejan esperando.
        if abiertas.fetch_add(1, SeqCst) >= CONEXIONES {
            abiertas.fetch_sub(1, SeqCst);
            continue;
        }
        let (foto, mandar, cuenta) = (foto.clone(), mandar.clone(), abiertas.clone());
        let hilo = std::thread::Builder::new().spawn(move || {
            let _ = atender(conexion, puerto, &foto, &mandar);
            cuenta.fetch_sub(1, SeqCst);
        });
        if hilo.is_err() {
            abiertas.fetch_sub(1, SeqCst);
        }
    }
}

fn atender(
    mut c: TcpStream,
    puerto: u16,
    foto: &Mutex<String>,
    mandar: &Sender<Orden>,
) -> io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(5)))?;
    c.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut b = Vec::new();
    let mut trozo = [0u8; 2048];
    let r = loop {
        match Pedido::desarmar(&b) {
            Some(Ok(p)) => {
                let json = foto.lock().map(|f| f.clone()).unwrap_or_default();
                break contestar(&p, puerto, &json, mandar);
            }
            Some(Err(())) => break Respuesta::texto("400 Bad Request", "pedido mal armado"),
            None if b.len() > LARGO_PEDIDO => {
                break Respuesta::texto("413 Content Too Large", "pedido demasiado largo")
            }
            None => {}
        }
        match c.read(&mut trozo)? {
            0 => return Ok(()),
            n => b.extend_from_slice(&trozo[..n]),
        }
    };
    c.write_all(&r.armar())
}

struct Pedido<'a> {
    metodo: &'a str,
    ruta: &'a str,
    encabezados: Vec<(&'a str, &'a str)>,
    cuerpo: &'a str,
}

impl<'a> Pedido<'a> {
    /// None = todavía falta; Err = no es HTTP.
    fn desarmar(b: &'a [u8]) -> Option<Result<Pedido<'a>, ()>> {
        let fin = b.windows(4).position(|v| v == b"\r\n\r\n")?;
        let Ok(cabeza) = std::str::from_utf8(&b[..fin]) else {
            return Some(Err(()));
        };
        let mut lineas = cabeza.split("\r\n");
        let mut primera = lineas.next().unwrap_or("").split(' ');
        let (Some(metodo), Some(ruta), Some(_)) = (primera.next(), primera.next(), primera.next())
        else {
            return Some(Err(()));
        };
        let encabezados: Vec<(&str, &str)> = lineas
            .filter_map(|l| l.split_once(':'))
            .map(|(n, v)| (n.trim(), v.trim()))
            .collect();
        let mut p = Pedido {
            metodo,
            ruta: ruta.split('?').next().unwrap_or(""),
            encabezados,
            cuerpo: "",
        };
        let largo = match p.encabezado("content-length").map(str::parse::<usize>) {
            None => 0,
            Some(Ok(n)) if n <= LARGO_PEDIDO => n,
            Some(_) => return Some(Err(())),
        };
        let cuerpo = b.get(fin + 4..fin + 4 + largo)?;
        match std::str::from_utf8(cuerpo) {
            Ok(t) => p.cuerpo = t,
            Err(_) => return Some(Err(())),
        }
        Some(Ok(p))
    }

    fn encabezado(&self, nombre: &str) -> Option<&'a str> {
        self.encabezados
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(nombre))
            .map(|(_, v)| *v)
    }
}

struct Respuesta {
    estado: &'static str,
    tipo: &'static str,
    cuerpo: String,
}

impl Respuesta {
    fn texto(estado: &'static str, cuerpo: &str) -> Respuesta {
        Respuesta {
            estado,
            tipo: "text/plain; charset=utf-8",
            cuerpo: cuerpo.to_string(),
        }
    }

    fn armar(&self) -> Vec<u8> {
        format!(
            "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\n\
             Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; \
             connect-src 'self'; img-src data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n{}",
            self.estado,
            self.tipo,
            self.cuerpo.len(),
            self.cuerpo
        )
        .into_bytes()
    }
}

fn contestar(p: &Pedido, puerto: u16, json: &str, mandar: &Sender<Orden>) -> Respuesta {
    let propio = |h: &str| {
        [format!("127.0.0.1:{puerto}"), format!("localhost:{puerto}")]
            .iter()
            .any(|x| h.eq_ignore_ascii_case(x))
    };
    if !p.encabezado("host").is_some_and(propio) {
        return Respuesta::texto("403 Forbidden", "este panel es sólo para esta compu");
    }
    match (p.metodo, p.ruta) {
        ("GET", "/") => Respuesta {
            estado: "200 OK",
            tipo: "text/html; charset=utf-8",
            cuerpo: PAGINA.to_string(),
        },
        ("GET", "/api/estado") => Respuesta {
            estado: "200 OK",
            tipo: "application/json",
            cuerpo: json.to_string(),
        },
        ("POST", "/api/orden") => {
            let de_aca = p
                .encabezado("origin")
                .is_none_or(|o| o.strip_prefix("http://").is_some_and(propio));
            if p.encabezado("x-panel") != Some("1") || !de_aca {
                return Respuesta::texto("403 Forbidden", "el pedido no viene de este panel");
            }
            match leer_orden(p.cuerpo) {
                Ok(o @ (Orden::Canales(_) | Orden::Ms(_))) => match mandar.send(o) {
                    Ok(()) => Respuesta::texto("200 OK", "ok"),
                    Err(_) => Respuesta::texto("503 Service Unavailable", "ya no está escuchando"),
                },
                Ok(_) => Respuesta::texto("400 Bad Request", "acá sólo se cambian canales y ms"),
                Err(e) => Respuesta::texto("400 Bad Request", &e),
            }
        }
        (_, "/" | "/api/estado" | "/api/orden") => {
            Respuesta::texto("405 Method Not Allowed", "método no permitido")
        }
        _ => Respuesta::texto("404 Not Found", "no existe"),
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    fn probar(texto: &str) -> (String, Vec<Orden>) {
        let (mandar, recibir) = channel();
        let p = match Pedido::desarmar(texto.as_bytes()) {
            Some(Ok(p)) => p,
            Some(Err(())) => return ("mal armado".into(), vec![]),
            None => return ("falta".into(), vec![]),
        };
        let r = contestar(&p, 8188, "{}", &mandar);
        (r.estado[..3].to_string(), recibir.try_iter().collect())
    }

    #[test]
    fn rutas_y_metodos() {
        let get = |ruta: &str| {
            probar(&format!(
                "GET {ruta} HTTP/1.1\r\nHost: 127.0.0.1:8188\r\n\r\n"
            ))
            .0
        };
        assert_eq!(get("/"), "200");
        assert_eq!(get("/api/estado?x=1"), "200");
        assert_eq!(get("/../etc/passwd"), "404");
        assert_eq!(get("/api/orden"), "405");
        assert_eq!(probar("hola\r\n\r\n").0, "mal armado");
        assert_eq!(probar("GET / HTTP/1.1\r\nHost: x").0, "falta");
        assert_eq!(
            probar("POST / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n").0,
            "mal armado"
        );
    }

    #[test]
    fn solo_para_esta_compu() {
        for (host, estado) in [
            ("127.0.0.1:8188", "200"),
            ("localhost:8188", "200"),
            ("127.0.0.1:9999", "403"),
            ("malo.example:8188", "403"),
            ("127.0.0.1.malo.example:8188", "403"),
        ] {
            let p = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert_eq!(probar(&p).0, estado, "{host}");
        }
        assert_eq!(
            probar("GET / HTTP/1.1\r\nAccept: */*\r\n\r\n").0,
            "403",
            "sin Host"
        );
    }

    #[test]
    fn cambiar_canales() {
        let post = |extra: &str, cuerpo: &str| {
            probar(&format!(
                "POST /api/orden HTTP/1.1\r\nHost: localhost:8188\r\n{extra}Content-Length: {}\r\n\r\n{cuerpo}",
                cuerpo.len()
            ))
        };
        let bien = "X-Panel: 1\r\nOrigin: http://localhost:8188\r\n";
        assert_eq!(
            post(bien, "canales 1,6,11"),
            ("200".into(), vec![Orden::Canales(vec![1, 6, 11])])
        );
        assert_eq!(post(bien, "ms 500"), ("200".into(), vec![Orden::Ms(500)]));
        assert_eq!(post(bien, "canal 99").0, "400");
        assert_eq!(post(bien, "estado").0, "400", "no es un cambio");
        assert_eq!(
            post("", "canal 6"),
            ("403".into(), vec![]),
            "sin el encabezado"
        );
        assert_eq!(
            post("X-Panel: 1\r\nOrigin: http://malo.example\r\n", "canal 6"),
            ("403".into(), vec![]),
            "desde otra página"
        );
    }

    #[test]
    fn textos_en_json() {
        assert_eq!(json_texto("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
        assert_eq!(json_texto("<script>&ñ"), "\"\\u003cscript\\u003e\\u0026ñ\"");
    }

    #[test]
    fn de_punta_a_punta() {
        let p = Panel::abrir(0).unwrap(); // puerto 0: uno libre
        p.publicar("{\"canal\":6}".into());
        let dir = p.direccion.strip_prefix("http://").unwrap().to_string();
        let pedir = |texto: String| {
            let mut c = TcpStream::connect(&dir).unwrap();
            c.write_all(texto.as_bytes()).unwrap();
            let mut r = String::new();
            c.read_to_string(&mut r).unwrap();
            r
        };
        let r = pedir(format!("GET /api/estado HTTP/1.1\r\nHost: {dir}\r\n\r\n"));
        assert!(
            r.starts_with("HTTP/1.1 200 OK\r\n") && r.ends_with("\r\n\r\n{\"canal\":6}"),
            "{r}"
        );
        let r = pedir(format!(
            "POST /api/orden HTTP/1.1\r\nHost: {dir}\r\nX-Panel: 1\r\nContent-Length: 7\r\n\r\ncanal 1"
        ));
        assert!(r.ends_with("\r\n\r\nok"), "{r}");
        assert_eq!(p.pedido(), Some(Orden::Canales(vec![1])));
        assert_eq!(p.pedido(), None);
    }
}
