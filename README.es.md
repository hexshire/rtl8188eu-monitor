# rtl8188eu-monitor

Convierte una antena **TP-Link TL-WN722N v2 o v3** (Realtek RTL8188EUS) en un monitor de WiFi: qué redes
hay cerca, con cuánta señal, y qué tan ocupado está cada canal. Es un driver completo que corre fuera del
kernel, escrito de cero en Rust y sin dependencias. **Sólo escucha: nunca transmite.**

[Read in English](README.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/panel-es-dark.png">
  <img src="docs/panel-es-light.png" alt="El panel web: ocupación de cada canal, tramas por segundo y la tabla de redes cercanas">
</picture>

<sub>El panel en modo demostración. Todas las redes de la imagen son inventadas.</sub>

## Qué trae

- **Un panel web**, en castellano y en inglés. Desde ahí también se eligen los canales.
- **Una interfaz de red en modo monitor**, `rtlmon0`. tcpdump y Wireshark la abren como a cualquier otra.
- **Un modo terminal** que muestra cada trama, y capturas `.pcap`.

Y da cosas que el driver del kernel (`rtl8xxxu`) no da:

- Qué tan ocupado está cada canal, medido por el propio chip.
- La verificación (FCS) de cada trama, incluso de las que llegan dañadas.
- El canal correcto de cada trama al saltar.
- Ninguna señal cuando la lectura del chip parece mala, en vez de una falsa.

Cómo se encontró cada una, con los números, está en **[docs/FINDINGS.md](docs/FINDINGS.md)** (en inglés).

## Probarlo sin la antena

En Linux o macOS, con [Rust](https://rustup.rs) 1.82 o más nuevo:

```bash
cargo run --release -- panel --demo
```

Y abrí http://127.0.0.1:8188. El barrio es inventado, pero sus tramas pasan por el mismo código que las de
verdad.

## Usarlo con la antena

Hace falta:

- **Linux.** Probado en Ubuntu 22.04 (kernel 6.8) y Pop!_OS 24.04 (kernel 7.2), los dos x86_64.
- **Una TL-WN722N v2 o v3.** `lsusb` la muestra como `2357:010c`. La v1 tiene otro chip y no sirve.
- **Su firmware**, que casi todas las distribuciones ya traen (`linux-firmware`, o `firmware-realtek` en
  Debian).
- **Ser root**, porque el programa le habla directo al dispositivo USB.

```bash
cargo build --release
```

```bash
sudo ./target/release/rtl8188eu panel
```

Mientras corre, le saca la antena a `rtl8xxxu`. Al cortarlo con Ctrl+C se la devuelve. Si la antena está
conectada a una red o ya está en modo monitor, el programa se niega a tomarla; para saltear eso a
propósito, `RTL8188EU_FORZAR=1`.

### Comandos

Sin argumentos, el programa muestra la lista completa.

| Comando | Qué hace |
|---|---|
| `panel` | El panel web, saltando por los canales 1 a 13 |
| `escuchar 11 30` | Muestra cada trama del canal 11 durante 30 segundos |
| `escuchar 1-13 --pcap aire.pcap` | Salta por todos los canales y guarda una captura para Wireshark |
| `interfaz 1,6,11` | Crea `rtlmon0`, saltando por tres canales |
| `orden canal 6` | Mueve al canal 6 la interfaz que está corriendo |
| `info` | Versión del chip, datos de fábrica y firmware |
| `medidores 1,6,11` | Ruido, ocupación y espectro |

### Como interfaz de red

```bash
sudo ./target/release/rtl8188eu interfaz 11
```

Desde otra terminal:

```bash
sudo tcpdump -i rtlmon0 -e -n
```

Otro programa puede cambiar el canal por un socket Unix. En Python:

```python
import socket

s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind("")                      # una dirección propia, para recibir la respuesta
s.settimeout(2)
s.sendto(b"canales 1,6,11", "/run/rtl8188eu.sock")
print(s.recv(4096).decode())    # "ok: canales [1, 6, 11], 250 ms en cada uno"
```

`ocupacion` devuelve qué tan ocupado estuvo cada canal desde la última vez que se preguntó, y `estado`, un
resumen.

## Para tener en cuenta

- **Se probó con una sola antena.** Otras con el mismo chip pueden andar: `RTL8188EU_ID=0bda:8179`, con el
  ID que te muestre `lsusb`. Si probás una, corré `scripts/probar.py` (más abajo) y abrí un issue con el
  resultado.
- **Antes de Linux 7.4, `rtl8xxxu` tiene un error** que puede arruinar memoria del kernel si se le saca la
  antena en mal momento. Pasó una vez probando esto. Ahora el programa baja la interfaz antes, para evitarlo
  ([detalles](docs/NOTAS.md#sacársela-a-rtl8xxxu-es-delicado)).
- **Sólo recibe, por diseño.** No hay código para mandar nada a los endpoints de transmisión del chip, y las
  colas y el camino de transmisión de la radio quedan apagados. No lo verifiqué con un analizador de espectro.
- **El panel es sólo para tu compu.** Escucha en `127.0.0.1` y no tiene clave: cualquiera con sesión en esa
  compu lo puede mirar y cambiar los canales.
- **Canales de 20 MHz y sólo 2,4 GHz.** El tráfico cifrado sigue cifrado.
- En algunos lugares es ilegal capturar tráfico ajeno. Averigualo antes.

## Cómo funciona

```
        rtl8188eu panel
               │
  ┌────────────▼──────────────── este programa ────────────────────────────────┐
  │ control transfers → registros, firmware, canal      bulk IN → tramas       │
  └────────────┬────────────────────────────────────────────▲──────────────────┘
               │ ioctl                                       │ 16 pedidos en vuelo
  ┌────────────▼──────────── kernel de Linux ────────────────┴─────────────────┐
  │                     usbfs  (/dev/bus/usb/BBB/DDD)                          │
  └────────────┬────────────────────────────────────────────▲──────────────────┘
               │ cable USB                                   │
  ┌────────────▼──────────── RTL8188EUS ─────────────────────┴─────────────────┐
  │  8051 + firmware   MAC (filtro)   baseband (CCK/OFDM, AGC)   radio 2,4 GHz │
  └────────────────────────────────────────────────────────────────────────────┘
                                                        )))  antena
```

Son unas 7000 líneas con sus comentarios, tablas y pruebas. **[docs/NOTAS.md](docs/NOTAS.md)** explica el
chip registro por registro.

| Archivo | Qué tiene |
|---|---|
| `usb.rs`, `sys.rs` | usbfs y las llamadas al sistema, a mano |
| `chip.rs`, `registros.rs`, `tablas.rs` | Encender el chip, sus registros, las tablas de inicio de Realtek |
| `efuse.rs`, `firmware.rs` | Su memoria de fábrica y el firmware de su microcontrolador |
| `rx.rs`, `ieee80211.rs` | Desarmar lo que llega: descriptor, señal, verificación, trama 802.11 |
| `escucha.rs`, `plan.rs` | El bucle de recepción y los saltos de canal |
| `medidores.rs` | Los medidores del propio chip |
| `red.rs` | Subir y bajar interfaces, y dejar quieta la del kernel antes de tomar la antena |
| `monitor.rs`, `pcap.rs` | `rtlmon0`, su socket de control, y las capturas |
| `panel.rs`, `panel.html`, `redes.rs` | El servidor web, la página y la tabla de redes |
| `demo.rs` | El barrio inventado |

## Pruebas

Las unitarias no necesitan la antena:

```bash
cargo test
```

La de punta a punta corre en Linux, como root. Con `--antena` usa la antena de verdad (unos 2 minutos). No
muestra nombres de redes ni direcciones, así que el resultado se puede compartir:

```bash
sudo python3 scripts/probar.py target/release/rtl8188eu
```

## Créditos y licencia

GPL-2.0-only. © 2026 [hexshire](https://github.com/hexshire).

El chip no tiene documentación pública. Lo que este driver sabe de él sale de:

- **`rtl8xxxu`**, el driver del kernel de Linux: © 2014-2017 Jes Sorensen, con partes © 2007-2011 Realtek
  Corporation. Las tablas de inicio están copiadas de ahí.
- **`phydm`**, del driver de Realtek que mantiene [aircrack-ng](https://github.com/aircrack-ng/rtl8188eus):
  © 2007-2017 Realtek Corporation. Muestra cómo usar los medidores.

El firmware no está incluido. Es de Realtek, y el programa lo lee de tu sistema.
