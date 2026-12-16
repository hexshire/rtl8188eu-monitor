// SPDX-License-Identifier: GPL-2.0-only
//! Los comandos cortos: `info`, `medidores` y `orden`.

use crate::chip::Antena;
use crate::firmware::Firmware;
use crate::ieee80211::{self, mac_texto};
use crate::opciones::leer_canales;
use crate::{atrapar_senales, efuse, medidores, registros, TERMINAR};
use std::io;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// Muestra qué chip es, qué dice el eFuse, y dejar que nos diga cuál era el estado.
pub fn presentar(antena: &Antena) -> io::Result<efuse::DatosEfuse> {
    println!(
        "endpoints: bulk IN {:#04x} ({} bytes por paquete), {} bulk OUT (no se usan)",
        antena.ep_entrada, antena.tamano_paquete, antena.salidas_bulk
    );
    let c = antena.identificar()?;
    println!(
        "chip: RTL8188E versión {} (\"cut\" {}), fabricado por {}{}",
        c.version_letra(),
        c.version,
        c.fabrica,
        if c.de_prueba { ", CHIP DE PRUEBA" } else { "" }
    );
    if c.de_prueba || c.version == 8 {
        // Lo mismo que rechaza el kernel: el cut I necesita otro firmware y otras tablas.
        return Err(io::Error::other(
            "esta versión del chip no está soportada (tampoco por rtl8xxxu)",
        ));
    }
    let e = efuse::interpretar(&antena.leer_efuse()?);
    if e.id_realtek != 0x8129 {
        println!(
            "¡ojo! el eFuse no empieza con 0x8129 (dice {:#06x}): puede estar vacío",
            e.id_realtek
        );
    }
    println!(
        "eFuse: MAC {}, USB {:04x}:{:04x}, \"{}\" / \"{}\" / serie {}",
        mac_texto(&e.mac),
        e.vid,
        e.pid,
        e.fabricante,
        e.producto,
        e.serie
    );
    println!(
        "       cristal {:#04x}, medidor térmico {:#04x}, plan de canales {:#04x}",
        e.cristal, e.termico, e.plan_de_canales
    );
    Ok(e)
}

pub fn info() -> io::Result<()> {
    atrapar_senales();
    let fw = Firmware::leer()?;
    println!(
        "firmware: {} ({} bytes de código), firma {:#06x}, versión {}.{}, compilado el {}",
        fw.origen.display(),
        fw.codigo.len(),
        fw.firma,
        fw.version,
        fw.subversion,
        fw.fecha_texto()
    );
    let antena = Antena::tomar()?;
    let r = (|| -> io::Result<()> {
        presentar(&antena)?;
        println!(
            "¿MAC prendido antes de empezar?: {}",
            if antena.mac_prendido()? { "sí" } else { "no" }
        );
        println!("encendiendo...");
        antena.encender()?;
        println!(
            "¿MAC prendido ahora?: {}",
            if antena.mac_prendido()? { "sí" } else { "no" }
        );
        println!("cargando el firmware en el 8051...");
        let inicio = Instant::now();
        antena.poner_firmware(&fw)?;
        println!(
            "el firmware arrancó en {} ms (MCU_FW_DL = {:#010x})",
            inicio.elapsed().as_millis(),
            antena.leer32(registros::MCU_FW_DL)?
        );
        Ok(())
    })();
    println!("apagando y devolviendo la antena...");
    let d = antena.devolver();
    r.and(d)
}

// ---------------------------------------------------------------------------------------------
// medidores: el ruido, la ocupación y el espectro que mide el chip
// ---------------------------------------------------------------------------------------------

pub fn medidores_cmd(args: &[String]) -> io::Result<()> {
    let mut canales = vec![1, 6, 11];
    let (mut pasadas, mut ancho_40) = (2, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--pasadas" => {
                pasadas = args
                    .get(i + 1)
                    .and_then(|x| x.parse().ok())
                    .filter(|&n: &usize| (1..=100).contains(&n))
                    .ok_or_else(|| io::Error::other("--pasadas: un número de 1 a 100"))?;
                i += 1;
            }
            "--40" => ancho_40 = true,
            otro => canales = leer_canales(otro)?,
        }
        i += 1;
    }
    atrapar_senales();
    let fw = Firmware::leer()?;
    let antena = Antena::tomar()?;
    let r = medir_con(&antena, &fw, &canales, pasadas, ancho_40);
    println!("apagando y devolviendo la antena...");
    let d = antena.devolver();
    r.and(d)
}

pub fn medir_con(
    antena: &Antena,
    fw: &Firmware,
    canales: &[u8],
    pasadas: usize,
    ancho_40: bool,
) -> io::Result<()> {
    let e = presentar(antena)?;
    println!("inicializando:");
    antena.inicializar(fw, e.cristal, canales[0])?;
    for &c in canales {
        if TERMINAR.load(Relaxed) {
            break;
        }
        antena.poner_canal(c)?;
        std::thread::sleep(Duration::from_millis(50));
        println!("\n=== canal {c} ({} MHz)", ieee80211::frecuencia(c));
        for igi in [0x1e, 0x32] {
            let r = medidores::piso_de_ruido(antena, igi, 10)?;
            println!(
                "ruido con IGI {:#04x}: {:.1} dBm (reportes crudos {:?})",
                r.igi, r.dbm, r.crudos
            );
        }
        // Si mide de verdad cuánto tiempo hay señal, con menos sensibilidad (IGI más alto)
        // tiene que dar menos.
        let mut textos = Vec::new();
        for igi in [0x1e, 0x28, 0x32, 0x3c] {
            let o = medidores::ocupacion_con_igi(antena, igi, 25_000)?;
            textos.push(format!(
                "IGI {igi:#04x}: {:.1}%{}",
                o.porcentaje(),
                if o.listo { "" } else { " (SIN aviso de listo)" }
            ));
        }
        println!(
            "ocupación en 100 ms según la sensibilidad: {}",
            textos.join(", ")
        );
        let igi = 0x3c;
        let inicio = Instant::now();
        let crudo = medidores::espectro(antena, igi, pasadas, ancho_40)?;
        let titulo = format!(
            "radio a {} MHz, {pasadas} pasadas",
            if ancho_40 { 40 } else { 20 }
        );
        mostrar_espectro(&titulo, &crudo, igi, inicio.elapsed());
    }
    Ok(())
}

pub fn mostrar_espectro(titulo: &str, crudo: &[f64], igi: u8, tardo: Duration) {
    let dbm: Vec<f64> = crudo.iter().map(|&x| medidores::a_dbm(x, igi)).collect();
    // Los dos puntos del centro (el 64 y el 65) traen siempre lo mismo (418 y 154): no es
    // señal, es el residuo de continua del receptor. No cuentan para la escala.
    let mut orden: Vec<f64> = dbm
        .iter()
        .enumerate()
        .filter(|(i, _)| !medidores::es_centro(*i))
        .map(|(_, &x)| x)
        .collect();
    orden.sort_by(|a, b| a.total_cmp(b));
    let (min, max) = (orden[0], orden[orden.len() - 1]);
    println!(
        "espectro, {titulo} ({} ms): mín {min:.1}, mediana {:.1}, máx {max:.1} dBm (sin el centro)",
        tardo.as_millis(),
        orden[orden.len() / 2]
    );
    let mut linea: Vec<char> = medidores::dibujo(&dbm, min, max).chars().collect();
    for (i, c) in linea.iter_mut().enumerate() {
        if medidores::es_centro(i) {
            *c = '·';
        }
    }
    println!("  |{}|", linea.into_iter().collect::<String>());
    println!("  reportes crudos, 16 por fila, de la frecuencia más baja a la más alta:");
    for fila in crudo.chunks(16) {
        let f: Vec<String> = fila.iter().map(|x| format!("{x:6.0}")).collect();
        println!("  {}", f.join(""));
    }
}

// ---------------------------------------------------------------------------------------------
// orden: el cliente del socket de control
// ---------------------------------------------------------------------------------------------

/// `rtl8188eu orden canal 6`: le manda la orden a un `rtl8188eu interfaz` que esté corriendo y
/// muestra lo que contesta. Para que pueda contestar, este lado también necesita una dirección:
/// un socket propio al lado del de control (en /run, que es sólo de root), que se borra al
/// terminar. (Desde Python es lo mismo: ver README.)
pub fn orden(args: &[String]) -> io::Result<()> {
    use std::os::unix::net::UnixDatagram;
    let (ruta, palabras) = match args {
        [a, r, resto @ ..] if a == "--control" => (r.as_str(), resto),
        resto => ("/run/rtl8188eu.sock", resto),
    };
    let carpeta = std::path::Path::new(ruta)
        .parent()
        .filter(|c| !c.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    let propia = carpeta.join(format!("rtl8188eu-orden-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&propia); // por si quedó de un `orden` cortado con el mismo PID
    let r = (|| -> io::Result<String> {
        let s = UnixDatagram::bind(&propia)?;
        s.set_read_timeout(Some(Duration::from_secs(3)))?;
        s.send_to(palabras.join(" ").as_bytes(), ruta)?;
        let mut buf = [0u8; 4096];
        let n = s.recv(&mut buf)?;
        Ok(String::from_utf8_lossy(&buf[..n]).into_owned())
    })();
    let _ = std::fs::remove_file(&propia);
    let respuesta = r.map_err(|e| {
        io::Error::new(
            e.kind(),
            format!(
                "no pude hablar con {ruta}: {e} (¿está corriendo `rtl8188eu interfaz`? ¿sos root?)"
            ),
        )
    })?;
    println!("{respuesta}");
    if respuesta.starts_with("error") {
        std::process::exit(1);
    }
    Ok(())
}
