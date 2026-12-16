// SPDX-License-Identifier: GPL-2.0-only
//! Leer una trama 802.11 (WiFi) por dentro: el encabezado y, en las de gestión, los datos que
//! importan (nombre de la red, canal, motivo de una desconexión). docs/NOTAS.md §7.
//!
//! El encabezado arranca siempre con 2 bytes de "Frame Control":
//!   bits 1:0 versión (siempre 0), bits 3:2 tipo, bits 7:4 subtipo, y un byte de banderas
//!   (bit 0 "hacia el AP", bit 1 "desde el AP", bit 3 reintento, bit 6 protegida/cifrada...).
//! Después 2 bytes de duración y entre 1 y 4 direcciones MAC, según el tipo.

pub type Mac = [u8; 6];

pub fn mac_texto(m: &Mac) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tipo {
    Gestion,
    Control,
    Datos,
    Extension,
}

#[derive(Debug, Clone)]
pub struct Trama<'a> {
    pub tipo: Tipo,
    pub subtipo: u8,
    pub banderas: u8,
    /// Dirección 1: a quién va (el receptor inmediato).
    pub destino: Mac,
    /// Dirección 2: quién la transmitió. ACK y CTS no la tienen.
    pub origen: Option<Mac>,
    /// Dirección 3: en las de gestión, el BSSID (la MAC de la red).
    pub direccion3: Option<Mac>,
    /// Número de secuencia (12 bits), si tiene.
    pub secuencia: Option<u16>,
    /// Lo que viene después del encabezado (sin el FCS).
    pub cuerpo: &'a [u8],
}

pub const BANDERA_REINTENTO: u8 = 0x08;
pub const BANDERA_PROTEGIDA: u8 = 0x40;

impl<'a> Trama<'a> {
    /// `b` es la trama SIN el FCS.
    pub fn desarmar(b: &'a [u8]) -> Option<Trama<'a>> {
        if b.len() < 10 {
            return None;
        }
        let fc = b[0];
        let banderas = b[1];
        let tipo = match (fc >> 2) & 3 {
            0 => Tipo::Gestion,
            1 => Tipo::Control,
            2 => Tipo::Datos,
            _ => Tipo::Extension,
        };
        let subtipo = fc >> 4;
        let mac = |i: usize| -> Option<Mac> { b.get(i..i + 6).map(|s| s.try_into().unwrap()) };
        let destino = mac(4)?;
        let (origen, direccion3, secuencia, largo_encabezado) = match tipo {
            Tipo::Control => match subtipo {
                // CTS y ACK: sólo la dirección del receptor.
                12 | 13 => (None, None, None, 10),
                _ => (mac(10), None, None, 16),
            },
            Tipo::Gestion | Tipo::Datos => {
                if b.len() < 24 {
                    return None;
                }
                let sec = u16::from_le_bytes([b[22], b[23]]) >> 4;
                let mut largo = 24;
                if tipo == Tipo::Datos {
                    if banderas & 0x03 == 0x03 {
                        largo += 6; // dirección 4 (entre dos AP, "WDS")
                    }
                    if subtipo & 0x08 != 0 {
                        largo += 2; // QoS
                        if banderas & 0x80 != 0 {
                            largo += 4; // control HT
                        }
                    }
                } else if banderas & 0x80 != 0 {
                    largo += 4;
                }
                (mac(10), mac(16), Some(sec), largo)
            }
            Tipo::Extension => (None, None, None, 10),
        };
        Some(Trama {
            tipo,
            subtipo,
            banderas,
            destino,
            origen,
            direccion3,
            secuencia,
            cuerpo: b.get(largo_encabezado..).unwrap_or(&[]),
        })
    }

    pub fn nombre(&self) -> &'static str {
        match (self.tipo, self.subtipo) {
            (Tipo::Gestion, 0) => "pedido de asociación",
            (Tipo::Gestion, 1) => "respuesta de asociación",
            (Tipo::Gestion, 2) => "pedido de reasociación",
            (Tipo::Gestion, 3) => "respuesta de reasociación",
            (Tipo::Gestion, 4) => "sondeo",
            (Tipo::Gestion, 5) => "respuesta a sondeo",
            (Tipo::Gestion, 8) => "beacon",
            (Tipo::Gestion, 9) => "ATIM",
            (Tipo::Gestion, 10) => "desasociación",
            (Tipo::Gestion, 11) => "autenticación",
            (Tipo::Gestion, 12) => "desautenticación",
            (Tipo::Gestion, 13) => "acción",
            (Tipo::Gestion, 14) => "acción sin ACK",
            (Tipo::Gestion, _) => "gestión (otra)",
            (Tipo::Control, 4) => "sondeo de beamforming",
            (Tipo::Control, 5) => "anuncio NDP",
            (Tipo::Control, 8) => "pedido de BlockAck",
            (Tipo::Control, 9) => "BlockAck",
            (Tipo::Control, 10) => "PS-Poll",
            (Tipo::Control, 11) => "RTS",
            (Tipo::Control, 12) => "CTS",
            (Tipo::Control, 13) => "ACK",
            (Tipo::Control, 14 | 15) => "fin de CF",
            (Tipo::Control, _) => "control (otra)",
            (Tipo::Datos, 0) => "datos",
            (Tipo::Datos, 4) => "nula",
            (Tipo::Datos, 8) => "datos QoS",
            (Tipo::Datos, 12) => "nula QoS",
            (Tipo::Datos, _) => "datos (otra)",
            (Tipo::Extension, _) => "extensión",
        }
    }

    /// La MAC de la red (BSSID). En las de datos depende de para dónde va la trama: hacia el AP
    /// (bit "a DS") es la dirección 1; desde el AP, la 2; entre estaciones, la 3.
    pub fn bssid(&self) -> Option<Mac> {
        match (self.tipo, self.banderas & 0x03) {
            (Tipo::Gestion, _) | (Tipo::Datos, 0) => self.direccion3,
            (Tipo::Datos, 1) => Some(self.destino),
            (Tipo::Datos, 2) => self.origen,
            _ => None, // entre dos AP (WDS) o control: no hay una sola red
        }
    }

    pub fn es_beacon_o_respuesta(&self) -> bool {
        self.tipo == Tipo::Gestion && (self.subtipo == 8 || self.subtipo == 5)
    }

    /// Los "elementos" de una trama de gestión: (id, contenido). En beacon y respuesta a sondeo
    /// vienen después de 12 bytes fijos (reloj del AP, intervalo y capacidades); en el sondeo, de
    /// entrada.
    pub fn elementos(&self) -> Vec<(u8, &'a [u8])> {
        let desde = match (self.tipo, self.subtipo) {
            (Tipo::Gestion, 8 | 5) => 12,
            (Tipo::Gestion, 4) => 0,
            _ => return Vec::new(),
        };
        let mut v = Vec::new();
        let mut c = self.cuerpo.get(desde..).unwrap_or(&[]);
        while c.len() >= 2 && c.len() >= 2 + c[1] as usize {
            let largo = c[1] as usize;
            v.push((c[0], &c[2..2 + largo]));
            c = &c[2 + largo..];
        }
        v
    }

    /// El nombre de la red (elemento 0), si viene. Vacío = "cualquiera" (en un sondeo) u oculto.
    pub fn ssid(&self) -> Option<String> {
        self.elementos()
            .into_iter()
            .find(|(id, _)| *id == 0)
            .map(|(_, s)| String::from_utf8_lossy(s).into_owned())
    }

    /// El canal que dice la red (elemento 3, "DS Parameter Set").
    pub fn canal_anunciado(&self) -> Option<u8> {
        self.elementos()
            .into_iter()
            .find(|(id, s)| *id == 3 && s.len() == 1)
            .map(|(_, s)| s[0])
    }

    /// Cómo se protege la red, según su beacon: "abierta", "wep", "wpa", "wpa2", "wpa3",
    /// "wpa2-wpa3", "empresa" (usuario y clave, 802.1X), "owe" (abierta pero cifrada) u "otra".
    pub fn seguridad(&self) -> &'static str {
        let elementos = self.elementos();
        // Elemento 48 (RSN): versión (2 bytes), cifrado del grupo (4), cuántos cifrados y cuáles
        // (2 + 4 por cada uno), cuántas formas de autenticar y cuáles (2 + 4 por cada una).
        if let Some((_, rsn)) = elementos.iter().find(|(id, _)| *id == 48) {
            let u16_en = |i: usize| {
                rsn.get(i..i + 2)
                    .map_or(0, |b| u16::from_le_bytes([b[0], b[1]]) as usize)
            };
            let desde = 8 + 4 * u16_en(6);
            let formas: Vec<u8> = (0..u16_en(desde))
                .filter_map(|i| rsn.get(desde + 2 + 4 * i..desde + 6 + 4 * i))
                .filter(|f| f[..3] == [0x00, 0x0f, 0xac])
                .map(|f| f[3])
                .collect();
            let alguna = |v: &[u8]| formas.iter().any(|f| v.contains(f));
            let (psk, sae) = (alguna(&[2, 4, 6]), alguna(&[8, 9, 24, 25]));
            return match (psk, sae) {
                (true, true) => "wpa2-wpa3",
                (true, false) => "wpa2",
                (false, true) => "wpa3",
                _ if alguna(&[1, 3, 5, 11, 12, 13]) => "empresa",
                _ if alguna(&[18]) => "owe",
                _ => "otra",
            };
        }
        // Sin RSN: el WPA viejo va en un elemento "del fabricante" de Microsoft, y el bit 4 de las
        // capacidades dice si hay algún cifrado (si no hay más nada, WEP).
        let wpa = elementos
            .iter()
            .any(|(id, e)| *id == 221 && e.starts_with(&[0x00, 0x50, 0xf2, 0x01]));
        let cifrada = self.cuerpo.get(10).is_some_and(|c| c & 0x10 != 0);
        match (wpa, cifrada) {
            (true, _) => "wpa",
            (false, true) => "wep",
            (false, false) => "abierta",
        }
    }

    /// El reloj del AP (TSF) que viaja dentro de los beacons, en µs.
    pub fn reloj_del_ap(&self) -> Option<u64> {
        if !self.es_beacon_o_respuesta() || self.cuerpo.len() < 8 {
            return None;
        }
        Some(u64::from_le_bytes(self.cuerpo[..8].try_into().unwrap()))
    }

    /// El motivo de una desautenticación/desasociación (2 bytes al principio del cuerpo).
    pub fn motivo(&self) -> Option<u16> {
        if self.tipo == Tipo::Gestion
            && (self.subtipo == 10 || self.subtipo == 12)
            && self.cuerpo.len() >= 2
        {
            Some(u16::from_le_bytes([self.cuerpo[0], self.cuerpo[1]]))
        } else {
            None
        }
    }
}

/// Algunos motivos de desconexión (802.11-2020, tabla 9-49).
pub fn motivo_texto(m: u16) -> &'static str {
    match m {
        1 => "sin especificar",
        2 => "la autenticación ya no vale",
        3 => "se va de la red",
        4 => "inactividad",
        5 => "el AP no da abasto",
        6 => "trama de clase 2 sin autenticar",
        7 => "trama de clase 3 sin asociar",
        8 => "se va del BSS",
        15 => "se venció el saludo de 4 pasos",
        _ => "otro",
    }
}

/// Canal de 2,4 GHz -> frecuencia central en MHz.
pub fn frecuencia(canal: u8) -> u16 {
    match canal {
        14 => 2484,
        c => 2407 + 5 * c as u16,
    }
}

#[cfg(test)]
mod pruebas {
    use super::*;

    #[test]
    fn seguridad_de_cada_red() {
        for tipo in [
            "abierta",
            "wep",
            "wpa",
            "wpa2",
            "wpa3",
            "wpa2-wpa3",
            "empresa",
            "owe",
        ] {
            let b = crate::demo::beacon(&[0x02, 0, 0, 0, 0, 1], "x", 6, tipo, 1, 0);
            let t = Trama::desarmar(&b[..b.len() - 4]).unwrap();
            assert_eq!(t.seguridad(), tipo);
        }
    }

    #[test]
    fn seguridad_con_un_elemento_cortado() {
        // Un RSN que promete más de lo que trae no tiene que romper nada.
        for largo in 0..20 {
            let mut b = crate::demo::beacon(&[0x02, 0, 0, 0, 0, 1], "x", 6, "abierta", 1, 0);
            b.truncate(b.len() - 4);
            b.extend_from_slice(&[48, largo]);
            b.extend(std::iter::repeat_n(0xff, largo as usize));
            assert_eq!(Trama::desarmar(&b).unwrap().seguridad(), "otra");
        }
    }
    use crate::rx::beacon_con_fcs;

    #[test]
    fn beacon() {
        let b = beacon_con_fcs();
        let t = Trama::desarmar(&b[..b.len() - 4]).unwrap();
        assert_eq!(t.nombre(), "beacon");
        assert_eq!(t.destino, [0xff; 6]);
        assert_eq!(mac_texto(&t.origen.unwrap()), "02:00:00:11:22:33");
        assert_eq!(t.secuencia, Some(1));
        assert_eq!(t.ssid().as_deref(), Some("casa"));
        assert_eq!(t.canal_anunciado(), Some(11));
        assert_eq!(t.reloj_del_ap(), Some(0));
        assert_eq!(t.bssid(), t.origen);
    }

    #[test]
    fn ack_sin_origen() {
        let mut b = vec![0xd4, 0x00, 0x00, 0x00];
        b.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let t = Trama::desarmar(&b).unwrap();
        assert_eq!(t.nombre(), "ACK");
        assert_eq!(t.origen, None);
        assert_eq!(t.destino, [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn desautenticacion() {
        let mut b = vec![0xc0, 0x00, 0x00, 0x00];
        b.extend_from_slice(&[0xff; 6]);
        b.extend_from_slice(&[0x02, 0x00, 0x00, 0x11, 0x22, 0x33]);
        b.extend_from_slice(&[0x02, 0x00, 0x00, 0x11, 0x22, 0x33]);
        b.extend_from_slice(&[0x00, 0x00, 0x07, 0x00]);
        let t = Trama::desarmar(&b).unwrap();
        assert_eq!(t.nombre(), "desautenticación");
        assert_eq!(t.motivo(), Some(7));
    }

    #[test]
    fn frecuencias() {
        assert_eq!(frecuencia(1), 2412);
        assert_eq!(frecuencia(11), 2462);
        assert_eq!(frecuencia(14), 2484);
    }
}
