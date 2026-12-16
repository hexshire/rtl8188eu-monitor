# What turned up inside the RTL8188EUS

Things I ran into while writing this driver that I couldn't find documented elsewhere. They may be
useful if you work on `rtl8xxxu` or any other RTL8188E driver. The full protocol notes, register by
register, are in [NOTAS.md](NOTAS.md) (in Spanish).

Everything comes from **one adapter** (TP-Link TL-WN722N v2/v3, RTL8188EU cut D, made by TSMC) on two
computers:

| | System | Firmware | Adapter |
|---|---|---|---|
| **A** | Pop!_OS 24.04, kernel 7.2 | 28.0 | far from the router (-63 dBm) |
| **B** | Ubuntu 22.04, kernel 6.8 | 11.1 | next to the router (-15 to -31 dBm) |

"Measured" means measured with this driver. What I only read in the kernel's code says so.

## 1. Some CCK frames get a signal reading 20 to 60 dB too low

**Symptom.** With `rtl8xxxu` on computer B, 1 to 25% of the frames from a router sitting right next to
the adapter show up at -65 or -95 dBm instead of -15 to -31. Beacons are the usual victims.

**Cause.** For OFDM frames the chip measures power. For CCK frames (1 to 11 Mbit/s) it doesn't: it
reports how the gain control was set, LNA state and VGA step, and the driver turns that into dBm
(`table[LNA] - 2 × VGA`). In the bad frames the gain really was about 24 dB too high. The signal
saturated the converter, CCK is robust enough to be decoded anyway, the CRC is fine, and the formula
gives a number that is far too low.

**The chip knows.** In CCK frames, byte 4 of the PHY status is a signal quality figure (lower is
better). `rtl8xxxu` doesn't look at it. Measured on channel 11, computer A:

| Transmitter | Quality, normal frames | Quality, bad frames |
|---|---|---|
| the router, network 1 | 7 | 65 |
| the router, network 2 | 7 | 65 |
| the router, network 3 | 7 | 151 |
| a station sending RTS | 7 | 94 |
| another network | 10 | 84 |
| another network | 9 | 58 |
| a strong network two channels away | 39 | 55 |

Out of 38,076 frames in two minutes, 325 from 16 transmitters were 20 dB or more below that
transmitter's median. All 325 were CCK. They weren't bursts, and they weren't a stale copy of the
previous frame's report: I checked both.

**What this driver does.** A CCK frame with quality above 50 gets no signal field in its radiotap
header. That catches 46 of the router's 47 bad readings and drops 2% of its good ones.

**Where it falls short.** It doesn't separate well for the strong network on a nearby channel (24 of
46 caught, 24% of good readings lost). Overall about 15% of healthy frames end up without a reading.
I preferred no number to a false one.

**If you use `rtl8xxxu`:** take the median per transmitter, or only trust OFDM frames.

## 2. Right after a hop, frames from the old channel get the new channel's label

`rtl8xxxu` labels each frame with whatever channel is configured when it processes it (read in the
code). Frames still in the chip's memory or in USB transfers belong to the previous channel.

This driver reads the chip's clock (TSF, `0x560`) right before retuning and compares it with each
frame's own timestamp (word 5 of the RX descriptor). Hopping over 13 channels every 250 ms, **403 of
4,997 frames (8%)** arrived after a hop but had started before it. Of the 125 beacons among them, 53
announce the old channel and 15 the new one; the rest announce a neighbour.

The edge isn't exact, because the clock is read just before the write that retunes. In another run, 1
of 26 beacons from a router was still labelled wrong.

## 3. A hop can cost 2 control transfers

Before each hop the kernel reads the radio's register `0x18` and then writes it. Reading a radio
register takes 6 control transfers. Nothing else in this driver writes to it, so it reads it once and
remembers the value: a hop is one transfer to read the clock and one to retune. Measured on computer
A, that went from 23.4 ms to **5.4 ms** per hop.

On computer B the same code takes **0.4 ms**. A control transfer takes about 2.5 ms on A and 0.25 ms on
B with the same adapter, so the difference is in the computer's USB side, not in the chip.

## 4. The chip can measure how busy a channel is

Realtek's own driver carries code (`phydm`) for meters that `rtl8xxxu` doesn't use. Three of them only
listen, and all three answer on this chip:

| Meter | Registers | Verdict |
|---|---|---|
| **Channel busy time** (CLM) | `0x890`, `0x894`, `0x8b4` bit 16, `0x8d0` | **Works.** It's what the panel shows |
| **Noise floor** | `0x80c` bit 25, `0x8f8` | Good for comparing channels. The absolute value moves 3 to 15 dB with the gain |
| **Spectrum** (PSD, 128 points) | `0x808`, `0x8b4` | Overall level agrees with the other two. Detail per frequency: couldn't validate it |

To measure busy time:

1. Write the period to the low half of `0x894`, in steps of 4 µs (up to 262 ms).
2. Take bit 8 of `0x890` to 0 and back to 1 to reset the block.
3. Take bit 0 of `0x890` from 0 to 1 to start.
4. When bit 16 of `0x8b4` goes up, the low half of `0x8d0` has the busy time, in the same units.

Reception carries on meanwhile. The check that convinced me: raising the threshold, so that only
strong signals count, lowers the reading on all seven channels I tried. Channel 5, for instance, goes
from 57% to 8.5%.

## 5. Two descriptor traps

- **The packet count is garbage when aggregation is off.** Bits 23:16 of word 2 said `0x28`, `0x50` or
  `0x88` with a single frame inside. Ignore them, and go on only while there are bytes left for another
  descriptor, as the kernel does.
- **HT flag with a legacy rate.** `rtl8xxxu` on kernel 6.8 once logged `Rate marked as an HT rate but
  passed status->rate_idx is not an MCS index: 253`. That's a descriptor with the HT bit set and rate
  9: the driver computes 9 - 12 = -3, which is 253 in a byte.

## 6. `rtl8xxxu` goes deaf after a few hours (cause not confirmed)

With this adapter on computer B (kernel 6.8), the kernel driver stops receiving every few hours. This
driver has run there for **61 hours straight: 32.4 million frames, no USB errors, no restarts**.

There's a good suspect. Up to Linux 7.3, `rtl8xxxu` throws away a receive request for good whenever
its USB transfer ends in an error. It starts with 32 and needs more than 8 waiting to submit them
again, so after enough errors it never receives anything else. Linux 7.4 fixes that
([2f77c6669410](https://git.kernel.org/torvalds/c/2f77c6669410)).

The evidence against: in those 61 hours this driver didn't see a single USB error. If you have this
problem, try a 7.4 kernel first.

## 7. Before Linux 7.4, unbinding `rtl8xxxu` at the wrong moment corrupts kernel memory

When a USB driver is unbound, the kernel first disables its endpoints. If `rtl8xxxu_start()` is running
at that instant, its receive requests fail and it returns an error, but by then it has already scheduled
`ra_watchdog`, its every-2-seconds task. A failed start is never stopped, so nothing cancels the task. The
driver's memory is freed and the task keeps running on it.

It isn't hard to hit: NetworkManager brings the interface up as soon as it appears, so taking the adapter
again right after giving it back is enough. It happened on computer B while starting this program five times
in a row. Some time later the kernel logged:

```
WARNING: CPU: 3 PID: 0 at kernel/time/timer.c:1739 __run_timers+0x2e6/0x300
```

That's the "timer without a function" check: the timer was in memory that already belonged to someone else.
It doesn't say whose timer it was, but the timing fits `ra_watchdog`. Three of the five takeovers caught the
interface about 50 ms old, and for two of them a whole number of its periods (2.048 s, after the kernel's
rounding) ends right at the warning.

Linux 7.4 fixes it ([4c58fb8944a2](https://git.kernel.org/torvalds/c/4c58fb8944a2)). A similar one, when
frames are arriving, was fixed in 7.3 ([6c080026ecc1](https://git.kernel.org/torvalds/c/6c080026ecc1)).

**What this driver does.** Before taking the adapter it asks NetworkManager to let go of the interface, brings
it down and waits for it to settle, so `rtl8xxxu` has already cancelled everything. With that in place, six
takeovers after a reboot of the same computer left no task running and no warning in the log. One of them was
at boot, while NetworkManager was still setting the interface up. If you unbind `rtl8xxxu` by any other means,
do the same.

**How to check.** While `rtl8xxxu` doesn't have the adapter, none of its tasks should run. This should print
nothing:

```bash
cd /sys/kernel/tracing && echo 1 > events/workqueue/workqueue_execute_start/enable && timeout 7 grep rtl8xxxu trace_pipe; echo 0 > events/workqueue/workqueue_execute_start/enable
```

## 8. What isn't there

- No raw samples: Realtek's "LA mode" exists only on newer chips.
- No CSI, so no presence detection from the shape of the channel.
- No public documentation or alternative firmware for the 8051 inside.
