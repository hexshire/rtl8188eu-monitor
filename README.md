# rtl8188eu-monitor

Turns a **TP-Link TL-WN722N v2 or v3** (Realtek RTL8188EUS) into a WiFi monitor: which networks are
around, how strong they are, and how busy each channel is. It's a complete driver that runs outside the
kernel, written from scratch in Rust with no dependencies. **It only listens: it never transmits.**

[Leer en español](README.es.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/panel-en-dark.png">
  <img src="docs/panel-en-light.png" alt="The web panel: busy time per channel, frames per second and a table of nearby networks">
</picture>

<sub>The panel in demo mode. Every network in the picture is made up.</sub>

## What you get

- **A web panel**, in English and Spanish. You can also pick the channels from it.
- **A monitor-mode network interface**, `rtlmon0`. tcpdump and Wireshark open it like any other.
- **A terminal mode** that prints every frame, and `.pcap` captures.

It also gives you things the kernel's driver (`rtl8xxxu`) doesn't:

- How busy each channel is, measured by the chip itself.
- The checksum of every frame, including the ones that arrive damaged.
- The right channel for each frame while hopping.
- No signal reading when the chip's looks wrong, instead of a false one.

How each of those was found, with the numbers, is in **[docs/FINDINGS.md](docs/FINDINGS.md)**. It may be
useful if you work on `rtl8xxxu`.

## Try it without the adapter

On Linux or macOS, with [Rust](https://rustup.rs) 1.82 or newer:

```bash
cargo run --release -- panel --demo
```

Then open http://127.0.0.1:8188. The neighbourhood is made up, but its frames go through the same code as
real ones.

## Use it with the adapter

You need:

- **Linux.** Tested on Ubuntu 22.04 (kernel 6.8) and Pop!_OS 24.04 (kernel 7.2), both x86_64.
- **A TL-WN722N v2 or v3.** `lsusb` shows it as `2357:010c`. The v1 has a different chip and won't work.
- **Its firmware**, which most distributions install by default (`linux-firmware`, or `firmware-realtek`
  on Debian).
- **Root**, because the program talks to the USB device directly.

```bash
cargo build --release
```

```bash
sudo ./target/release/rtl8188eu panel
```

While it runs, it takes the adapter away from `rtl8xxxu`. When you stop it with Ctrl+C, it gives it back.
If the adapter is connected to a network or already in monitor mode, the program refuses to take it; set
`RTL8188EU_FORZAR=1` to override that.

### Commands

Command names and messages are in Spanish. Run the program with no arguments for the full list in English.

| Command | What it does |
|---|---|
| `panel` | The web panel, hopping over channels 1 to 13 |
| `escuchar 11 30` | *Listen*: prints every frame on channel 11 for 30 seconds |
| `escuchar 1-13 --pcap air.pcap` | Hops over all channels and saves a capture for Wireshark |
| `interfaz 1,6,11` | *Interface*: creates `rtlmon0`, hopping over three channels |
| `orden canal 6` | *Order*: moves the running interface to channel 6 |
| `info` | Chip version, factory data and firmware |
| `medidores 1,6,11` | *Meters*: noise, busy time and spectrum |

### As a network interface

```bash
sudo ./target/release/rtl8188eu interfaz 11
```

From another terminal:

```bash
sudo tcpdump -i rtlmon0 -e -n
```

Another program can change the channel through a Unix socket. In Python:

```python
import socket

s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
s.bind("")                      # an address of our own, to get the answer
s.settimeout(2)
s.sendto(b"canales 1,6,11", "/run/rtl8188eu.sock")
print(s.recv(4096).decode())    # "ok: canales [1, 6, 11], 250 ms en cada uno"
```

`ocupacion` returns how busy each channel was since the last time you asked, and `estado` a summary.

## Good to know

- **One adapter tested.** Other adapters with the same chip may work: `RTL8188EU_ID=0bda:8179`, with
  your `lsusb` ID. If you try one, run `scripts/probar.py` (below) and open an issue with the result.
- **Before Linux 7.4, `rtl8xxxu` has a bug** that can corrupt kernel memory if the adapter is taken from it at
  the wrong moment. It happened once while testing this. The program now brings the interface down first to
  avoid it ([details](docs/FINDINGS.md#7-before-linux-74-unbinding-rtl8xxxu-at-the-wrong-moment-corrupts-kernel-memory)).
- **Receive-only by design.** There's no code to send anything to the chip's transmit endpoints, and the
  transmit queues and the radio's transmit path stay off. I haven't checked it with a spectrum analyser.
- **The panel is only for your own computer.** It listens on `127.0.0.1` and has no password: anyone
  logged in on that computer can look at it and change channels.
- **20 MHz channels, 2.4 GHz only.** Encrypted traffic stays encrypted.
- Capturing other people's traffic is illegal in some places. Check before you do it.

## How it works

```
        rtl8188eu panel
               │
  ┌────────────▼──────────────── this program ─────────────────────────────────┐
  │ control transfers → registers, firmware, channel    bulk IN → frames       │
  └────────────┬────────────────────────────────────────────▲──────────────────┘
               │ ioctl                                       │ 16 requests in flight
  ┌────────────▼──────────── Linux kernel ───────────────────┴─────────────────┐
  │                     usbfs  (/dev/bus/usb/BBB/DDD)                          │
  └────────────┬────────────────────────────────────────────▲──────────────────┘
               │ USB cable                                   │
  ┌────────────▼──────────── RTL8188EUS ─────────────────────┴─────────────────┐
  │  8051 + firmware   MAC (filter)   baseband (CCK/OFDM, gain)   2.4 GHz radio│
  └────────────────────────────────────────────────────────────────────────────┘
                                                        )))  antenna
```

The code is about 7,000 lines with its comments, tables and tests. The comments are in Spanish, and so are
the protocol notes: **[docs/NOTAS.md](docs/NOTAS.md)** explains the chip register by register.

| File | What's in it |
|---|---|
| `usb.rs`, `sys.rs` | usbfs and the system calls, by hand |
| `chip.rs`, `registros.rs`, `tablas.rs` | Powering the chip up, its registers, Realtek's init tables |
| `efuse.rs`, `firmware.rs` | Its factory memory and its microcontroller's firmware |
| `rx.rs`, `ieee80211.rs` | Taking apart what arrives: descriptor, signal, checksum, 802.11 frame |
| `escucha.rs`, `plan.rs` | The receive loop and the channel hopping |
| `medidores.rs` | The chip's own meters |
| `red.rs` | Bringing interfaces up and down, and settling the kernel's before taking the adapter |
| `monitor.rs`, `pcap.rs` | `rtlmon0`, its control socket, and captures |
| `panel.rs`, `panel.html`, `redes.rs` | The web server, the page and the table of networks |
| `demo.rs` | The made-up neighbourhood |

## Tests

The unit tests need no hardware:

```bash
cargo test
```

The end-to-end test runs on Linux, as root. Add `--antena` to run it with the real adapter (about 2
minutes). It doesn't print network names or addresses, so the output is safe to share:

```bash
sudo python3 scripts/probar.py target/release/rtl8188eu
```

## Credits and license

GPL-2.0-only. © 2026 [hexshire](https://github.com/hexshire).

The chip has no public documentation. What this driver knows about it comes from:

- **`rtl8xxxu`**, the Linux kernel driver: © 2014-2017 Jes Sorensen, with portions © 2007-2011 Realtek
  Corporation. The init tables are copied from it.
- **`phydm`**, from Realtek's own driver, as maintained by
  [aircrack-ng](https://github.com/aircrack-ng/rtl8188eus): © 2007-2017 Realtek Corporation. It shows how
  to use the meters.

The firmware isn't included. It belongs to Realtek, and the program reads it from your system.
