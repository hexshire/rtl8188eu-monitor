# Notas del protocolo del RTL8188EU (TP-Link TL-WN722N v2/v3)

Lo que sigue lo saqué leyendo el driver del kernel de Linux
`drivers/net/wireless/realtek/rtl8xxxu/` (`8188e.c`, `core.c`, `regs.h`, `rtl8xxxu.h`; GPL-2.0,
versiones 6.8 y la de diciembre 2026, que para el 8188E son iguales), y para comparar, el driver
viejo de Realtek que estuvo en `drivers/staging/r8188eu` hasta 2022. Está escrito con mis palabras;
los números (registros, bits, tablas) son hechos del hardware y hay que usarlos tal cual.

Todo esto se probó con una sola antena: chip **RTL8188EU versión D, fabricado por TSMC**, 1 antena
(1T1R). Las mediciones salen de dos compus:

| | Sistema | Firmware `rtl8188eufw.bin` | Dónde estaba la antena |
|---|---|---|---|
| **compu A** | Pop!_OS 24.04, kernel 7.2 | 28.0 (15262 bytes) | lejos del router (-63 dBm) |
| **compu B** | Ubuntu 22.04, kernel 6.8 | 11.1 (13904 bytes) | al lado del router (-15 a -31 dBm) |

El formato del firmware es el mismo en las dos versiones. Las direcciones MAC de este texto y de las
pruebas están cambiadas.

## 1. La antena vista desde USB

- Vendor/Product `2357:010c` (TP-Link). Adentro hay un RTL8188EUS: radio de 2,4 GHz, 802.11b/g/n,
  150 Mbit/s, una antena. La v1 de la TL-WN722N es otro chip (Atheros AR9271): no sirve.
- USB 2.0, **una configuración, una interfaz** (la 0) de clase `0xff` ("vendor specific": el
  protocolo es propio de Realtek), con 3 endpoints, todos bulk de 512 bytes:
  - `0x81` **bulk IN**: todo lo que recibe la radio (tramas y reportes del firmware).
  - `0x02` y `0x03` **bulk OUT**: dos colas de transmisión (alta y normal). No las usamos.
  - No tiene endpoint de interrupción: los avisos del chip llegan por el bulk IN (§6.5).
- Linux le ata `rtl8xxxu` y crea la interfaz `wlx...` ("wl" + "x" + la MAC).

### Tomarla y devolverla

1. Se abre `/dev/bus/usb/BBB/DDD` (usbfs).
2. Se deja quieta la interfaz `wlx...`: se le pide a NetworkManager que la suelte
   (`nmcli device set wlx... managed no`), se la baja y se espera un momento. Por qué, más abajo.
3. `USBDEVFS_DISCONNECT_CLAIM`: desata a `rtl8xxxu` y reclama la interfaz en un solo paso. Al
   desatarse, `rtl8xxxu` **apaga el chip y le hace un reset USB** (`rtl8xxxu_disconnect`): lo
   recibimos apagado, como recién enchufado.
4. Al terminar: se apaga el chip (la misma secuencia que el kernel), se libera la interfaz, reset
   USB, y `USBDEVFS_CONNECT` ("buscale un driver"): `rtl8xxxu` la vuelve a tomar, la reinicia de
   cero y reaparece `wlx...`. Si el programa muere a mitad de camino, un `Drop` hace lo mismo.
   Lo único que no se puede atajar es un `kill -9`: la antena queda prendida y **sin driver**. El
   próximo `rtl8188eu` la toma así (el firmware que quedó corriendo se reinicia) y al terminar
   igual pide `USBDEVFS_CONNECT`, aunque cuando la tomó no tuviera driver: si no, quedaba sin
   driver hasta desenchufarla (pasó en las pruebas).

### Sacársela a `rtl8xxxu` es delicado

`rtl8xxxu` tiene dos errores que aparecen al sacarle la antena en mal momento. En los dos le queda una
tarea pendiente que corre después de que liberó su memoria, y pisa lo que haya ahí:

- **Mientras recibe.** La tarea que vuelve a pedir datos (`rx_urb_wq`) puede correr tarde. Arreglado en
  Linux 7.3 (commit `6c080026ecc1`); algunas distribuciones lo pasaron a kernels más viejos (el 6.8.0-149
  de Ubuntu ya lo trae).
- **Mientras se levanta la interfaz.** Al desatar un driver, lo primero que hace el kernel es cortarle el
  USB. Si en ese instante `rtl8xxxu_start` está a mitad de camino, no puede mandar sus pedidos de
  recepción y devuelve error, pero ya dejó programada su tarea de cada 2 s (`ra_watchdog`). Como el
  arranque "falló", nadie la cancela. Arreglado en Linux 7.4 (commit `4c58fb8944a2`).

El segundo no es difícil de provocar: NetworkManager levanta la interfaz apenas aparece, así que alcanza
con volver a tomar la antena enseguida de devolverla. Pasó en la compu B, probando el programa cinco veces
seguidas. Un rato más tarde el kernel avisó:

```
WARNING: CPU: 3 PID: 0 at kernel/time/timer.c:1739 __run_timers+0x2e6/0x300
```

Es el control de "temporizador sin función": el temporizador estaba en memoria que ya era de otro. No dice
de quién era, pero los tiempos calzan con `ra_watchdog`: tres de las cinco tomas agarraron a la interfaz
recién aparecida (unos 50 ms antes), y en dos de ellas la cuenta de vueltas de 2,048 s hasta el aviso da
justo. (Son 2 s más el redondeo a 64 ms de la rueda de temporizadores del kernel.)

Por eso el paso 2. Con la interfaz abajo, `rtl8xxxu` ya canceló todo, y sin NetworkManager nadie la
levanta en el medio. Se puede comprobar: mientras la antena la tiene este programa, `rtl8xxxu` no tiene que
correr ninguna tarea. `scripts/probar.py --antena` lo mira con el evento `workqueue_execute_start` del
kernel. Con el arreglo, después de reiniciar esa misma compu, se tomó la antena seis veces (una de ellas al
arrancar, mientras NetworkManager todavía estaba armando la interfaz): ninguna tarea suelta y ningún aviso.

## 2. Hablar con el chip

### Registros: control transfers

Todo el chip es un único espacio de 64 KB de registros. Se lee y se escribe con **control
transfers "vendor"** por el endpoint 0:

| Campo | Leer | Escribir |
|---|---|---|
| `bmRequestType` | `0xC0` (hacia la compu, vendor, dispositivo) | `0x40` (hacia el chip) |
| `bRequest` | `0x05` | `0x05` |
| `wValue` | **la dirección del registro** | ídem |
| `wIndex` | `0` | `0` |
| `wLength` | 1, 2 o 4 | 1, 2 o 4 (o hasta 196 para el firmware) |

Los valores van en **little endian**. Hay un solo pedido (`bRequest` es siempre el mismo) y la
dirección dice todo. El mapa:

| Direcciones | Qué hay |
|---|---|
| `0x0000-0x00ff` | sistema: energía, relojes, resets, eFuse, el microcontrolador 8051 |
| `0x0100-0x02ff` | DMA y memoria de paquetes: las colas entre el USB y la radio |
| `0x0400-0x07ff` | el **MAC**: arma, filtra y contesta tramas 802.11 |
| `0x0800-0x0fff` | el **baseband** (PHY): el procesamiento de la señal (CCK, OFDM, ganancia) |
| `0x1000-0x1fff` | una ventana de 4 KB para cargar el firmware (§5) |
| `0xfe00-0xfeff` | la parte USB del chip |

Los registros que usa este driver están en `src/registros.rs`, con el nombre del kernel al lado.

### La radio: un bus serie adentro del chip

La radio (el "RF 6052") es un bloque aparte, con sus propios registros de 20 bits (`0x00`-`0xff`).
No está en el mapa: se le habla por un bus serie de 3 cables que maneja el baseband.

- **Escribir** un registro de la radio = una sola escritura de 32 bits al registro `0x840` del
  baseband: `(número de registro << 20) | dato`. El baseband lo manda por el bus.
- **Leer** son 4 pasos con el registro `0x824`: poner la dirección en los bits 30:23 y generar un
  flanco de subida en el bit 31 (escribirlo en 0 y después en 1); esperar 100 µs; y leer el
  resultado en `0x8a0` o `0x8b8` (según el bit 8 de `0x820` diga "modo SI" o "modo PI").

Los registros de la radio que importan: `0x00` (modo; 0 = apagada) y `0x18` (canal en los bits
9:0, ancho de banda en los 11:10, y el bit 15 dispara la calibración del oscilador).

## 3. El eFuse: la memoria de fábrica

512 bytes que se graban **una sola vez** en la fábrica (cada bit es un fusible que se quema). Como
no se puede borrar, no guarda los datos "planos" sino una lista de parches:

- Un encabezado de 1 byte: bits 7:4 = sección (cada sección son 8 bytes del mapa), bits 3:0 =
  qué palabras de 2 bytes **no** vienen (bit en 1 = falta).
- Si los 5 bits de abajo del encabezado son `01111`, es un encabezado largo de 2 bytes para
  secciones de la 16 en adelante (3 bits de sección en el primero, 4 en el segundo).
- Después, 2 bytes por cada palabra que viene. Un encabezado `0xff` = fin.
- Si la fábrica se equivocó, agrega más adelante un parche que pisa al viejo.

Leer un byte del eFuse físico: escribir la dirección en `0x31`/`0x32` (registro `EFUSE_CTRL`),
bajar el bit 31 (pide la lectura), esperar a que el chip lo vuelva a subir, y el dato queda en los
8 bits de abajo. Antes hay que escribir `0x69` en `0xcf` ("abrir") y prender la alimentación de
1,2 V del eFuse y su cargador.

Del mapa lógico armado, lo que importa en el 8188EU:

| Dónde | Qué | En la antena de prueba |
|---|---|---|
| `0x00` | `0x8129` = "eFuse válido de Realtek" | `29 81` |
| `0x10` | potencias de transmisión por grupo de canales | (no se usan) |
| `0xb9` | **ajuste fino del cristal** (6 bits) | `0x2f` |
| `0xba` | medidor térmico | `0x16` |
| `0xd0`, `0xd2` | VID y PID del USB | `2357`, `010c` |
| `0xd7` | **la MAC** | 6 bytes |
| `0xdd`... | fabricante, producto, serie (como textos USB) | "Realtek", "802.11n NIC", "00E04C0001" |

El cristal es el reloj de referencia de 40 MHz de toda la radio. Ningún cristal sale perfecto:
la fábrica midió cuánto se corre éste y anotó un valor para un capacitor de ajuste. Si no se
carga, la radio queda unos kHz corrida y le cuesta más entender las tramas.

## 4. Arranque (lo que hace `rtl8xxxu_init_device` + `rtl8xxxu_start`, sin lo de transmitir)

Todo esto es `Antena::inicializar` en `src/chip.rs`.

1. **Encender** (`rtl8188eu_power_on`). El chip tiene tres estados de energía: apagado,
   "emulación" y activo. Se saca el modo suspendido (`0x04` bits 11-12), se espera a que la
   alimentación esté lista (`0x04` bit 17), se pone el baseband en reset, se pide "prender el MAC"
   (`0x04` bit 8, que el chip baja solo cuando terminó), y se prenden los motores de DMA en `0x100`
   (`CR`). **Ojo**: `MAC_TX` y `MAC_RX` de `CR` van más tarde: el 8188E tiene un error de diseño y,
   si se prenden antes de fijar el límite de la memoria de recepción, toma uno más grande que el
   real.
2. **Memoria de paquetes.** El chip tiene una memoria compartida: 169 páginas de 128 bytes para
   transmitir y el resto (9,5 KB, hasta `0x25ff`) para recibir. Se reparte entre colas, se dice qué
   cola usa qué endpoint, y se fija el límite (`0x116`). Es casi todo de transmisión, pero se arma
   igual para dejar al chip como lo deja el kernel.
3. **Firmware** (§5).
4. **Tablas** (`src/tablas.rs`): 92 registros del MAC, 192 del baseband, 130 filas de la tabla de
   ganancia (AGC) y 95 de la radio. Son valores que midió Realtek; nadie los documentó, sólo se
   copian. En el medio: el ajuste del cristal del eFuse.
5. **Límites de TX, tabla LLT** (la lista encadenada de páginas de transmisión, 176 escrituras) y
   recién ahora `MAC_TX | MAC_RX`.
6. **Recepción**: 32 bytes de estado del PHY con cada trama (`0x60f` = 4, en unidades de 8), el
   filtro (§6), una trama por transferencia (sin juntar), y prender los bloques CCK y OFDM del
   baseband (`0x800` bits 24-25).
7. **20 MHz y calibración del oscilador** ("LC calibration"): se prende el bit 15 del registro
   `0x18` de la radio y se esperan 100 ms. Es interna, no transmite.
8. **Prender la radio** (`0x1f` = 7) y el **canal** (§8). La ganancia inicial del AGC (IGI) en
   `0x1e`, como el kernel.

### Lo que este driver hace distinto del kernel, a propósito

| Qué | Kernel | Acá | Por qué |
|---|---|---|---|
| Caminos de la radio en OFDM (`0xc04`) | RX A + **TX A** | sólo RX A | no transmitir |
| Colas de transmisión (`TXPAUSE`, `0x522`) | `0x00` (andando) | `0xff` (todas frenadas) | no transmitir |
| Nuestra MAC (`0x610`) | la de la placa | `00:00:00:00:00:00` | el chip contesta ACK sólo a tramas dirigidas a su MAC; a esta no le escribe nadie |
| Filtro (`0x608`) | descarta CRC malo, sin FCS | **acepta todo**, con FCS | §6 |
| Reportes de TX del firmware | prendidos | apagados | no transmitimos |
| Tipo de enlace del puerto 0 (`MSR`, `0x102`) | no lo toca en monitor (queda en 0) | 0 a propósito | "sin enlace": nunca manda beacons propios |
| Función de beacon (`0x550` bit 3) | sólo con interfaz de estación | sólo si el reloj TSF no cuenta | para saber cuándo llegó cada trama (§8) |
| Calibración IQ (IQK) | la hace | no | ver abajo |
| Tasas de respuesta, tiempos EDCA/SIFS, reintentos, potencia de TX, tiempos de beacon | los configura | no | son todos de transmisión |

La **calibración IQ** corrige el desbalance entre las dos mitades (I y Q) del mezclador. Para
hacerla la radio se transmite un tono a sí misma por adentro. El kernel la hace, pero con esta
antena la parte de recepción ya le falla ("RX IQK failed" en el log del kernel 6.8): el kernel
escucha sin esa corrección. Por eso no la hacemos (y no
transmitimos ni siquiera hacia adentro).

## 5. El firmware

Adentro del chip hay un **microcontrolador 8051** (el mismo diseño de Intel de 1980). Corre un
firmware de Realtek que maneja cosas de tiempo real: ahorro de energía, reportes de transmisión,
despertar la compu por WiFi. Para escuchar casi no hace falta, pero el chip lo espera.

Archivo (`/lib/firmware/rtlwifi/rtl8188eufw.bin`, del paquete `linux-firmware`):

| Bytes | Qué | En el de Ubuntu |
|---|---|---|
| 0-1 | firma: `0x88eX` (12 bits de chip + variante) | `0x88e1` |
| 4-5, 6 | versión, subversión | 11.1 |
| 8-11 | fecha de compilación en BCD (mes, día, hora, minuto) | 21/01 11:27 |
| 12-13 | largo del código | 13872 |
| 32... | el código para la RAM del 8051 | empieza con `02 45 4e`: `LJMP 0x454e` |

Cargarlo:

1. Prender el 8051 (`0x02` bit 10). Si ya había un firmware corriendo (`0x80` bit 7), reiniciarlo.
2. Abrir la ventana de carga (`0x80` bit 0), poner al 8051 en reset (`0x80` bit 19) y borrar el
   checksum viejo (`0x80` bit 2).
3. Por cada página de 4 KB del código: elegir la página en los 3 bits de abajo de `0x82`, y
   escribirla en la ventana `0x1000-0x1fff` en pedazos de 196 bytes (control transfers grandes).
4. Cerrar la ventana. Esperar a que el chip diga "checksum bien" (`0x80` bit 2).
5. Decir "listo" (`0x80` bit 1), reiniciar el 8051 y esperar a que el firmware avise que arrancó
   (`0x80` bit 6). `rtl8188eu info` muestra cuánto tardó.

## 6. Recepción

### 6.1 El filtro

El registro `RCR` (`0x608`, 32 bits) decide qué tramas pasan del aire al USB. Una placa normal
sólo deja pasar lo de "su" red y lo dirigido a ella. Para escuchar todo:

| Bit | Nombre | Qué hace |
|---|---|---|
| 0 | AAP | unicast a **cualquier** dirección |
| 1-3 | APM, AM, AB | unicast a la nuestra, multicast, broadcast |
| 5 | APWRMGT | tramas de ahorro de energía |
| 8 | **ACRC32** | **también las que llegaron con CRC malo** (marcadas, §6.3) |
| 9 | AICV | también las que fallaron al descifrar |
| 11-13 | ADF, ACF, AMF | todas las de datos, control y gestión |
| 28 | APP_PHYSTS | adjuntar el estado del PHY |
| 31 | **APP_FCS** | **dejar el FCS (el CRC de 4 bytes) al final** |

Y lo que NO tiene: los bits 6-7 (`CHECK_BSSID`), que filtran por red. Además: los mapas por
subtipo `0x6a0`/`0x6a2`/`0x6a4` (gestión/control/datos) en `0xffff`, y el filtro de multicast
`0x620` en todos unos.

`rtl8xxxu` en modo monitor **no** pide ACRC32 (salvo que se cree la interfaz con `fcsfail`) ni
APP_FCS: el chip tira las tramas dañadas, y las sanas llegan sin FCS. Un programa que escucha con
él sólo puede confiar en que el chip no se equivocó: no tiene cómo comprobarlo.

### 6.2 Lo que llega por el bulk IN

Cada transferencia trae una trama (pedimos que no las junte):

```
 0        24                     56   57-59
 ├────────┼──────────────────────┼────┼─────────────────────────────────┬──────┐
 │descrip.│ estado del PHY (32 B)│rel.│ trama 802.11                    │ FCS  │
 │ 24 B   │ (si "con PHY")       │0-3 │ (largo = "largo" - 4)           │ 4 B  │
 └────────┴──────────────────────┴────┴─────────────────────────────────┴──────┘
```

El **descriptor** son 6 palabras de 32 bits en little endian (`struct rtl8xxxu_rxdesc16`):

| Palabra | Bits | Qué |
|---|---|---|
| 0 | 13:0 | largo de la trama (con el FCS) |
| 0 | 14 | **CRC malo** (el chip lo calculó y no coincide) |
| 0 | 15 | error de descifrado |
| 0 | 19:16 | largo del estado del PHY, en unidades de 8 bytes (4 → 32) |
| 0 | 22:20 | tipo de cifrado que reconoció |
| 0 | 25:24 | bytes de relleno antes de la trama |
| 0 | 26 | viene el estado del PHY |
| 2 | 23:16 | cuántas tramas trae la transferencia, si las juntara. **Sin juntar no sirve**: la antena manda cualquier cosa (0x28, 0x50, 0x88...) con una sola trama adentro (§12) |
| 3 | 5:0 | **velocidad**: 0-3 = 1/2/5,5/11 Mbit/s (CCK), 4-11 = 6-54 (OFDM), 12+ = MCS0... (HT) |
| 3 | 6 | es HT (802.11n) |
| 3 | 8, 9 | preámbulo corto, 40 MHz |
| 3 | 15:14 | **0 = trama del aire; 1, 2, 3 = reporte del firmware** |
| 5 | 31:0 | **el reloj del chip (µs) cuando empezó a llegar** |

Si el chip juntara varias tramas (no lo pedimos), cada una empieza alineada a 128 bytes.

### 6.3 El FCS

Los últimos 4 bytes de toda trama 802.11 son un CRC-32 de todo lo anterior (el mismo de Ethernet
y de zip, polinomio `0xedb88320` al revés). El driver lo verifica por su cuenta y lo compara con
el bit 14 del chip: si alguna vez no coinciden, algo anda mal en el chip o en el driver
(`desacuerdos` en el resumen).

### 6.4 El estado del PHY y la señal

32 bytes con lo que midió el baseband (`struct rtl8723au_phy_stats`). Lo que importa:

| Byte | En CCK (1-11 Mbit/s) | En OFDM/HT |
|---|---|---|
| 0 | | ganancia del camino A |
| 4 | calidad de la señal | **potencia total medida** (`pwdb_all`) |
| 5 | **reporte del AGC: bits 7:5 = LNA, 4:0 = VGA** | corrimiento de frecuencia |
| 15 | | relación señal/ruido (medios dB) |
| 27 | | bit 1 = guarda corta |

- **OFDM**: el chip mide la potencia de verdad. Señal = `pwdb_all / 2 - 110` dBm.
- **CCK**: el chip **no mide** la potencia; reporta en qué estado tenía los amplificadores cuando
  recibió la trama. El **LNA** (amplificador de bajo ruido, 8 estados) y el **VGA** (amplificador
  variable, 32 pasos de 2 dB) los ajusta solo el AGC (control automático de ganancia) para que la
  señal llegue siempre al mismo nivel al conversor. Si hizo falta poca ganancia, la señal era
  fuerte, y al revés. `rtl8xxxu` lo convierte así: `tabla[LNA] - 2 × VGA`, con la tabla
  `29, 20, 12, 3, -6, -15, -24, -33` (para chips anteriores al "cut I", como éste, que según
  Realtek "sólo usa LNA 3 y 7"). El driver viejo de Realtek usaba otra cuenta que da la misma
  forma pero 7 dB menos. Las dos están en `src/rx.rs`.

### 6.5 Reportes del firmware (rpt_sel ≠ 0)

Por el mismo bulk IN llegan cosas que no son tramas: 1 y 2 = reportes de transmisión (no
transmitimos, no deberían aparecer), 3 = un aviso de interrupción (el chip no tiene endpoint de
interrupción, y con el bit 4 de `0xfe55` los avisos vienen por acá). Se cuentan aparte.

## 7. La trama 802.11 por dentro

- **Frame Control** (2 bytes): bits 3:2 = tipo (0 gestión, 1 control, 2 datos), bits 7:4 =
  subtipo, y banderas (bit 0 "hacia el AP", bit 1 "desde el AP", bit 3 reintento, bit 6 cifrada).
- Duración (2 bytes) y direcciones:
  - **Gestión y datos**: 3 direcciones (destino, origen, y la red o la tercera parte según las
    banderas) y número de secuencia (12 bits). Datos con QoS: 2 bytes más.
  - **Control**: ACK y CTS tienen **sólo el destino** (por eso en la lista salen sin origen);
    RTS, BlockAck y PS-Poll tienen destino y origen.
- **Beacon** (gestión, subtipo 8): 8 bytes del reloj del AP, intervalo, capacidades, y una lista
  de elementos `(id, largo, datos)`: el 0 es el nombre de la red (SSID), el 3 el canal.
- **Desautenticación** (12) y **desasociación** (10): 2 bytes de motivo.

## 8. Cambio de canal

En 2,4 GHz el canal N está en `2407 + 5 × N` MHz (el 14 en 2484). Cambiar de canal es tocar sólo
la radio: leer el registro `0x18`, poner el canal en los bits 9:0 y "20 MHz" (`11`) en los 11:10,
y escribirlo. Son 7 control transfers (leer la radio lleva 6), un par de milisegundos. La parte
de 20 MHz del baseband (`0x603` bit 2, `0x800`/`0x900` bit 0) se configura una vez al arrancar.

**Qué trama es de qué canal.** Cuando se salta, quedan tramas del canal viejo en camino (en la
memoria del chip y en los pedidos USB). `rtl8xxxu` les pone el canal que esté configurado cuando
las procesa, o sea el nuevo: por eso se ven "fugas" de un canal en otro. Este driver lee
el reloj del chip (`0x560`, TSF, en µs) justo antes de cambiar y lo compara con el reloj de cada
trama (palabra 5 del descriptor): lo que empezó a llegar antes es del canal viejo.

Por las dudas, al arrancar el driver se fija si el TSF avanza; si no, prende la "función de
beacon" (`0x550` bit 3), que en otros chips de Realtek es lo que lo hace contar (el kernel la
prende sólo con una interfaz de estación). No transmite nada: el puerto queda "sin enlace"
(`0x102` = 0) y las colas frenadas. Con la antena, el TSF contaba solo.

**Cuánto tarda un salto.** El kernel lee el registro `0x18` de la radio antes de cada escritura;
leer la radio son 6 control transfers, y en la compu A cada control transfer tarda ~3 ms: 23 ms por
salto, un 10% del tiempo si se salta cada 250 ms. Como nadie más toca ese registro, el driver lo
lee una vez al arrancar y después usa el último valor escrito: un salto son 2 control transfers
(leer el reloj y escribir la radio), **5,4 ms** medidos. Releído de la radio después de escribirlo
da lo mismo (`0x07c01` para el canal 1: canal en 9:0, `11` = 20 MHz en 11:10), y el bit 15 de la
calibración vuelve solo a 0, así que reusar el valor no recalibra en cada salto.

**El borde no es exacto.** El reloj se lee justo *antes* de escribir la radio, y la escritura es
un control transfer de un par de milisegundos: lo que empieza a llegar del canal viejo en ese
rato queda anotado con el canal nuevo. Saltando por 1, 6 y 11 desde `rtlmon0` (§13), 1 de los 26
beacons de un router que está en el 11 quedó anotado en el 1. Se podría afinar leyendo el reloj
también *después* de escribir y tomando el medio, a cambio de un control transfer más por salto.

## 9. Bonus: por qué `rtl8xxxu` anota mal la señal de parte de las tramas

El síntoma, escuchando con `rtl8xxxu` en la compu B: del router que está al lado (-15 a -31 dBm),
entre 1 y 25% de las tramas salen a -65 o -95 dBm. Son del mismo equipo (misma numeración, mismo
reloj, misma velocidad y largo).

Lo que se podía decir **leyendo el código**, antes de probar con la antena:

1. **No es un error de cuenta.** La fórmula es la misma en 6.8 y en la versión actual, y la de
   Realtek da la misma forma. Los beacons van a 1 Mbit/s, o sea CCK: la "señal" es el reporte del
   AGC, no una medición (§6.4).
2. **Los números delatan qué reportó el chip.** Con la tabla del kernel: -95 = LNA 7 y VGA 31, que
   es **la ganancia máxima** (el piso de la fórmula). -65 = LNA 7 y VGA 16. Las fuertes
   (-15/-31) = LNA 3 y VGA 9 a 17. O sea: en las tramas "débiles" el chip dice que tenía el LNA
   en su estado de más ganancia, el que usa cuando no hay nada en el aire. Con una señal de
   -15 dBm y esa ganancia la radio estaría saturada; si igual entendió la trama es porque el CCK a
   1 Mbit/s aguanta mucho.
3. **Conclusión provisoria**: para esas tramas el reporte del AGC **no corresponde a la trama**.
   Hipótesis a medir: (a) **ráfagas**: un router con varias redes manda sus beacons uno detrás
   del otro, y el AGC no llega a reajustarse; (b) **reporte repetido**: el chip entrega el mismo
   byte de AGC que la trama anterior.

### Lo que midió la antena (compu A, canal 11, 120 s, 38076 tramas, `rtl8188eu senal 11 120`)

Lejos del router (-63 dBm), el fenómeno aparece igual:

- De **0,1% a 7%** de las tramas de cada equipo son "caídas" (20 dB o más por debajo de su
  mediana): 325 en total, de 16 equipos distintos (routers y celulares).
- **Las 325 son CCK** (1-11 Mbit/s). Ninguna es OFDM: en OFDM el chip mide la potencia (§6.4).
- **En todas, el reporte dice LNA 7**, el mismo estado que las normales del mismo equipo, pero el
  **VGA unos 12 pasos (~24 dB) más alto** que el normal de ese equipo:

  | Equipo | Normales | Caídas |
  |---|---|---|
  | el router | LNA 7, VGA 13-17 (-63 dBm) | LNA 7, VGA 26 (-85 dBm) |
  | red 2 | LNA 7, VGA 9 (-51 dBm) | LNA 7, VGA 21-25 |
  | red 3 | LNA 7, VGA 11 (-55 dBm) | LNA 7, VGA 22-25 |
  | red 4 (débil) | LNA 7, VGA 18 (-69 dBm) | LNA 7, VGA 29-31: el piso, -95 dBm |

- **No son ráfagas**: en general las caídas no vienen más pegadas a la trama anterior que las
  normales (en la mayoría de los equipos, menos).
- **No es un reporte viejo**: casi nunca repiten el reporte de la trama anterior (9 de 325).

O sea: en esas tramas el chip reporta ~24 dB más de ganancia de la que usa normalmente con ese
mismo equipo (y si eso pasa del máximo, queda clavado en el piso de -95 dBm). Cerca del router,
como en la compu B (-15/-31 dBm, donde lo normal es LNA 3), el salto incluye además el cambio de
LNA 3 a 7 (36 dB): por eso ahí se veía -65 o -95.

Las dos hipótesis de arriba quedaron descartadas con datos. La pista que faltaba la dio otro byte
del mismo estado del PHY: en CCK, el **byte 4 es la calidad de la señal** que midió el chip (cuánto
se parece lo recibido al código de Barker; **más bajo es mejor**: el driver viejo de Realtek lo
traduce a "100%" por debajo de 20 y a "0%" por encima de 64). Otro minuto en el canal 11:

| Equipo | Calidad de las normales | Calidad de las caídas |
|---|---|---|
| el router, primera red | 7 | 65 |
| el router, segunda red | 7 | 65 |
| el router, tercera red | 7 | 151 |
| un equipo que manda RTS | 7 | 94 |
| red 5 | 10 | 84 |
| red 6 | 9 | 58 |
| red 2 (está en el canal 9: se la oye de costado) | 39 | 55 |

**Conclusión**: el reporte no miente. En esas tramas el **control automático de ganancia (AGC)
de CCK de verdad quedó ~24 dB arriba** de lo que correspondía: la señal entró saturada al
conversor, y por eso el propio chip midió una calidad pésima. El CCK (1-11 Mbit/s) es tan robusto
que igual entiende la trama, y el CRC da bien. Lo más probable es que el AGC haya arrancado
enganchado con otra señal más débil (una trama de otro canal o una que no llegó a entender) y no
haya bajado la ganancia cuando empezó la fuerte. `rtl8xxxu` no mira la calidad en CCK: convierte
esa ganancia a dBm como si fuera buena, y sale 20-60 dB por debajo de la real.

**El arreglo** (en este driver): si una trama CCK llega con calidad peor que 50, su señal se
marca como dudosa (`-85?dBm` en la lista) y no se anota en el `.pcap`; las OFDM no tienen el
problema (el chip mide la potencia). `rtl8188eu senal` muestra cuántas caídas y cuántas normales
marca el filtro.

**Si usás `rtl8xxxu`**: la mediana por transmisor sale bien, porque las caídas son pocas. O se
pueden usar sólo las tramas OFDM.

### Cómo anda el filtro (compu A, canal 11, 60 s, `rtl8188eu senal 11 60`)

| Transmisor | Caídas que marca | Normales que marca de más |
|---|---|---|
| el router | 46 de 47 | 16 de 725 (2%) |
| un equipo que manda RTS | 22 de 22 | 6 de 581 (1%) |
| red 2, muy fuerte (-51 dBm) | 24 de 46 | 114 de 484 (24%) |

Con el router anda: en lo que entrega `rtlmon0` (§13), sus beacons con número quedaron entre -81 y
-59 dBm (mediana -65) y **ninguno** 20 dB o más por debajo de la mediana; en la captura anterior,
sin el filtro, había 6 y llegaban a -89.

Pero no es perfecto. Con la red 2 la calidad CCK ya viene mediocre en las tramas normales
(mediana 41) y no separa. Realtek tampoco se fía de ella: en su driver
(`odm_HWConfig.c`), si la potencia pasa de 40% (unos -60 dBm) ni la mira y pone calidad 100. En
total el filtro deja sin número a ~15% de las tramas sanas (1017 de 6686), bastante más que las
caídas de verdad (167): pierde lecturas buenas para no dar ninguna falsa. Afinarlo pide más
datos (la calidad de los transmisores lejanos, y de los ACK y CTS, que no dicen quién los manda).

## 10. Pista: por qué `rtl8xxxu` se traba

Con esta antena, `rtl8xxxu` deja de recibir cada tantas horas. Lo que quedó en el log del kernel
(6.8) una de esas veces:

```
Rate marked as an HT rate but passed status->rate_idx is not an MCS index [0-76]: 253 (0xfd)
WARNING: ... at net/mac80211/rx.c:5389 ieee80211_rx_list
```

Un descriptor llegó con "HT" (palabra 3, bit 6) y velocidad 9 (36 Mbit/s, de las viejas). Eso no
existe: `rtl8xxxu` calcula `9 - 12 = -3`, que en un byte es 253, y mac80211 protesta. Es un
**descriptor basura**. Dos cosas a mirar con este driver:

- El resumen cuenta las "tasas imposibles" y las transferencias "rotas". Si aparecen antes de que
  se trabe, el chip está entregando basura (¿se llenó la memoria de recepción?, `desbordes` en el
  resumen lee el aviso `0xbc` bit 8).
- Hasta Linux 7.3, `rtl8xxxu` pierde para siempre cada pedido de recepción cuya transferencia USB
  termina con un error. Arranca con 32 y los vuelve a mandar cuando se juntan más de 8 esperando:
  después de bastantes errores no llega más a ese número y deja de recibir. Linux 7.4 lo arregla
  (commit `2f77c6669410`, septiembre de 2026). Este driver destraba el endpoint y sigue. No está
  confirmado que sea eso lo que traba a esta antena: en 61 horas, este driver no vio ni un error USB.

## 11. Referencias

- `drivers/net/wireless/realtek/rtl8xxxu/8188e.c`: tablas, encendido/apagado, canal, IQK.
- `.../core.c`: `rtl8xxxu_init_device` (el orden de todo), `rtl8xxxu_read_efuse`,
  `rtl8xxxu_download_firmware`, `rtl8xxxu_parse_rxdesc16`, `rtl8723au_rx_parse_phystats`.
- `.../regs.h`: los registros. `.../rtl8xxxu.h`: el descriptor, el estado del PHY, el eFuse.
- `drivers/staging/r8188eu/hal/odm_HWConfig.c` (Linux 5.15): la fórmula de señal de Realtek.
- `include/uapi/linux/usbdevice_fs.h`: usbfs.
- `drivers/net/tun.c` (`tun_get_user`, `TUNSETLINK`) e `include/uapi/linux/if_tun.h`: la interfaz TUN
  (§13). `include/uapi/linux/if_arp.h`: `ARPHRD_IEEE80211_RADIOTAP` = 803.
- https://www.radiotap.org: los campos del encabezado radiotap.

## 12. Lo que se vio con la antena (compu A)

- **`info`**: identificó el chip (versión D, TSMC) y leyó el eFuse por hardware con los mismos
  valores que había volcado `rtl8xxxu` (MAC, cristal `0x2f`, textos). El firmware 28.0 arrancó en
  549 ms (`MCU_FW_DL` = `0x000300c6`: listo, checksum bien, arrancó, corriendo en RAM, página 3).
  Al devolverla, `rtl8xxxu` la volvió a tomar sola y reapareció `wlx...`.
- **Arranque completo**: 3,7 s (del orden de 1500 control transfers de ~2,5 ms cada uno, más 300 ms
  de esperas de la radio).
- **Primer error, ya corregido**: el campo "cuántas tramas" (palabra 2) trae basura cuando no se
  juntan (la primera trama decía 0x50). El código le creyó y se pasó del final de la transferencia;
  ahora sigue sólo si hay bytes para otro descriptor, como el kernel. El `Drop` de seguridad
  funcionó: aun con el pánico, apagó la antena y se la devolvió a `rtl8xxxu`.
- **Un solo canal** (el 11, 15 s): 4463 tramas (297/s): gestión 2214, control 1974, datos 272. 1285
  dañadas, y **en las 4463 coinciden el CRC del chip y el nuestro**: el FCS viene dentro del largo
  del descriptor, como suponía. Ninguna transferencia rota, ningún error USB. Del router se oyen ~6
  beacons por segundo de cada red (está lejos y se pierden algunos).
- **Saltando** (canales 1-13, 250 ms cada uno, 30 s): 4997 tramas, 119 saltos, tramas en los 13
  canales. Los beacons sanos, según el canal en que se los oyó (filas) y el que anuncian (columnas):
  la diagonal domina, y lo de afuera es una red fuerte oída en los canales vecinos (el 12 y el 13,
  que nadie usa, oyen al 11):

  ```
          1   2   3   4   5   6   7   8   9  10  11  12  13
     1: 162   0   0   0   0   3   0   0   1   0   0   0   0
     2:  91   7   0  15   0   0   0   0   0   0   0   0   0
     6:   0   0   0   4   2  84   7   0   0   0   0   0   0
    11:   0   0   0   0   0   0   0   0  13   4 147   0   0
    13:   0   0   0   0   0   0   0   0   0   0  76   0   0
  ```

- **La corrección de canal funciona**: 403 tramas (8%) llegaron después de un salto pero habían
  empezado en el canal anterior. De los 125 beacons entre ellas, 53 anuncian justo el canal
  anterior (el que les puso este driver) y sólo 15 el nuevo (el que les pondría `rtl8xxxu`); 99
  quedan más cerca del nuestro. O sea: con el criterio de `rtl8xxxu` (el canal que esté puesto al
  procesarlas), ~8% de lo que se oye saltando quedaría con el canal equivocado. Es lo que dice su
  código; con él no se midió.
- **Salto rápido** (canales 1, 6 y 11, 15 s): 59 saltos de 5,4 ms (antes 23,4). La diagonal sigue
  mandando: en el 1 se oyeron 380 beacons del canal 1, en el 6 226 del 6, en el 11 356 del 11.
- **Desbordes**: el aviso de "se llenó la memoria de recepción" (`0xbc` bit 8) apareció una sola
  vez por corrida, aun en las de 2 minutos. Lo más probable es que sea del arranque: la recepción
  se prende en el paso 5 y las tramas se empiezan a leer recién al final (~2 s después), y en ese
  rato los 9,5 KB de memoria se llenan.

## 13. La antena como interfaz de red (`rtlmon0`)

`rtl8188eu interfaz` hace que la antena aparezca como una placa WiFi en modo monitor más:
`rtlmon0`. Cualquier programa que sepa leer una interfaz de monitor del kernel (tcpdump,
Wireshark, scapy) la usa sin saber que atrás hay un programa y no un driver.

### Una interfaz de mentira: TUN

El kernel tiene "placas de red de mentira" que maneja un programa del otro lado: se abre
`/dev/net/tun`, se pide una interfaz con el ioctl `TUNSETIFF`, y desde ahí cada `write` en ese
archivo es un paquete que el kernel ve como **recibido** por la interfaz, y cada `read` devuelve un
paquete que alguien quiso **mandar** por ella.

Los detalles que importan:

| Paso | Qué | Por qué |
|---|---|---|
| `TUNSETIFF` con `IFF_TUN` | interfaz TUN, no TAP | con TAP el kernel leería los primeros 14 bytes como un encabezado Ethernet, y ahí está el radiotap |
| sin `IFF_NO_PI` | cada paquete lleva 4 bytes adelante (`struct tun_pi`: banderas y protocolo) | sin ellos, TUN sólo acepta IPv4 o IPv6 (mira el primer nibble) y tira el resto |
| protocolo `ETH_P_ALL` (`0x0003`) | lo que va en esos 4 bytes | ningún protocolo del kernel puede registrarse para recibir con ese número (los que piden "todos" van a otra lista, la de tcpdump), así que nadie intenta interpretar las tramas. mac80211 usa `ETH_P_802_2` con "para otro equipo", que TUN no deja elegir |
| `TUNSETLINK` 803 | el tipo de enlace: `ARPHRD_IEEE80211_RADIOTAP` | el mismo de las interfaces de monitor de mac80211: libpcap ve "802.11 plus radiotap" y sabe leerlas. **El valor va directo en el ioctl, no un puntero** (`tun->dev->type = (int) arg`), y sólo se puede con la interfaz abajo |
| `disable_ipv6` = 1 | `/proc/sys/net/ipv6/conf/rtlmon0/` | no es una interfaz para IP: así el kernel no intenta mandar nada por ella |
| `SIOCSIFFLAGS` con `IFF_UP` | levantarla (`ip link set rtlmon0 up`) | sobre un socket cualquiera |

Cada trama sale igual que en el `.pcap`: 4 bytes de `tun_pi`, el encabezado radiotap (reloj del
chip, banderas con "trae FCS" y "FCS malo", velocidad, canal *corregido* (§8), señal si no es
dudosa (§9), MCS) y la trama con su FCS. Un `write` por trama: en TUN cada `write` es un paquete
entero, entra todo o nada.

Si nadie está escuchando `rtlmon0`, el kernel no tiene a quién darle las tramas y las cuenta como
"dropped" en `ip -s link`: es normal. Si alguien manda algo por `rtlmon0`, el kernel lo cuenta
como "TX" (para él, se lo pasó al driver), nos llega como lectura de `/dev/net/tun` y se tira: el
resumen lo cuenta como "pedidos de transmitir tirados". No hay camino a la antena: el driver no
tiene código para el bulk OUT.

Si alguien la baja (`ip link set rtlmon0 down`), los `write` dan error de E/S: se avisa una vez,
se cuentan como "sin entregar" y se sigue. Al subirla, vuelve a entregar.

La interfaz no es persistente: cuando el programa cierra el archivo (al terminar, o si se cae),
el kernel la borra sola.

### El socket de control: cambiar de canal desde otro programa

Con una placa del kernel, el canal se cambia con `iw dev wlx... set channel 6`. Acá lo hace un
socket Unix de **datagramas** en `/run/rtl8188eu.sock`: cada datagrama es una orden de texto, y
el driver contesta al que la mandó (si tiene dirección):

| Orden | Qué hace | Respuesta |
|---|---|---|
| `canal 6` | se queda en el 6 (va ya) | `ok: canal 6` |
| `canales 11,1,11,6` | recorre esos (va ya al primero); se pueden repetir | `ok: canales [11, 1, 11, 6], 250 ms en cada uno` |
| `ms 200` | tiempo en cada canal (20 a 60000) | `ok: ...` |
| `estado` | | el canal, el plan y el resumen de lo escuchado |
| `ocupacion` | | qué parte del tiempo estuvo ocupado cada canal desde la última vez (§14): `ok: 1=45.2 6=30.0 11=60.5 en 61 s` |
| otra cosa | | `error: órdenes: canal N \| canales LISTA \| ms N \| estado \| ocupacion` |

Datagramas y no una conexión: una orden es un mensaje, y no hay que manejar clientes conectados.
Para recibir la respuesta, el que manda necesita una dirección propia: `rtl8188eu orden` usa un
socket al lado del de control (en `/run`) que borra al terminar, y en Python alcanza con
`s.bind("")` (Linux le inventa una dirección "abstracta", que no es un archivo). El archivo del
socket queda con permisos `0600`: para mandar una orden hay que poder escribirlo, o sea ser root.

El bucle principal mira el socket cada vez que vuelve del `poll` del USB (como mucho cada 100 ms),
así que una orden tarda eso en aplicarse, más los 5,5 ms del salto. Las órdenes no se imprimen
(un programa que salta de canal manda cuatro por segundo): se cuentan en el resumen, y sólo se
imprimen las que dan error.

**Encerrado en un servicio**: anda adentro de un servicio de systemd muy encerrado
(`RestrictAddressFamilies=AF_UNIX AF_NETLINK AF_PACKET`, `DevicePolicy=closed`, sin `/run`
escribible). Para eso `levantar` usa un socket **Unix** en el ioctl `SIOCSIFFLAGS` (el kernel le pasa
a la interfaz los pedidos que el socket no conoce: no hace falta uno de red), el socket de control va
donde diga `--control` (por ejemplo, el `RuntimeDirectory` del servicio), y alcanza con abrir los
dispositivos USB (`DeviceAllow=char-usb_device`) y `/dev/net/tun`. Escribir
`/proc/sys/net/ipv6/...` ahí falla (`ProtectKernelTunables`) y no importa.

**En la compu B** arranca en **387 ms** y salta de canal en **0,4 ms**, contra 3,8 s y 5,4 ms en la A.
El código es el mismo: la diferencia está en cuánto tarda cada control transfer (en la A, ~2,5 ms; en
la B, ~0,25 ms). La antena va en otro puerto y otra controladora USB, así que la lentitud es de la
compu, no del chip. Recibe ~245 tramas por segundo sin errores USB y sin el desborde del arranque (el
chip no alcanza a llenar su memoria en 387 ms). Consume 5,2% de un núcleo y 1 MB de memoria.

**Vigía**: como interfaz se corre para siempre, así que si pasan 60 s sin recibir nada
(`--sin-tramas`, 0 = nunca) el programa sale con error, devolviendo la antena. La idea es que lo
corra systemd con `Restart=always`: si el chip se trabó, vuelve a empezar de cero.

### Lo que se vio (compu A)

- **Sin la antena** (`rtl8188eu interfaz-sin-antena`, beacons inventados): `ip -d link` dice
  `link/ieee802.11/radiotap`, `tun type tun pi on`; NetworkManager la deja "unmanaged"; tcpdump
  abre "link-type IEEE802_11_RADIO" y decodifica todo (reloj, velocidad, frecuencia, señal, nombre
  de la red, canal). Las órdenes andan con `rtl8188eu orden`, con Python y con `nc -uU`.
- **Con la antena**, canal 11: tcpdump muestra las redes, RTS/CTS, ACK, datos, las
  dañadas como `bad-fcs`, y las dudosas sin señal. En 70 s: 13214 tramas, **todas entregadas**
  salvo las 344 de los 2 s en que se bajó la interfaz a propósito; 50 saltos pedidos por el socket
  (1, 6 y 11) de 5,5 ms; un paquete mandado por `rtlmon0` quedó tirado. Al terminar, la interfaz y
  el socket desaparecen y `rtl8xxxu` retoma la antena (tarda ~8 s en volver a crear `wlx...`).
- **Aguante**: 26 minutos en la compu A, con otro programa cambiando de canal por el socket 4 veces
  por segundo: 293109 tramas, **todas entregadas**; el CRC del chip y el nuestro coinciden en todas;
  ningún error USB ni transferencia rota; 5872 saltos, ninguno con error ni sin respuesta. Y en la
  compu B, **61 horas seguidas**: 32,4 millones de tramas, sin errores USB y sin tener que
  reiniciarlo ninguna vez (`rtl8xxxu` ahí se traba cada pocas horas, §10).

## 14. Los medidores escondidos del chip

Buscando qué más hace la gente con esta antena: casi todos la usan para pentesting
(inyectar tramas, desconectar equipos, redes falsas), todo con transmisión. Pero leyendo el código
que Realtek escribió para sus propios drivers (`phydm`, en el driver `rtl8188eus` que mantiene
aircrack-ng) aparecen tres medidores que **sólo escuchan** y que ni `rtl8xxxu` ni este driver
usaban. El driver de Realtek para este chip tenía una función de espectro, `GetPSDData()`, que
Linux borró en 2021 porque nadie la llamaba.

| Medidor | Registros | Cómo se usa (según Realtek) |
|---|---|---|
| **Piso de ruido** | `0x80c` bit 25, `0x8f8` | El chip mide todo el tiempo la potencia que entra cuando no llega ninguna trama. Se congela ese reporte (bit 25), se lee el byte bajo de `0x8f8` (con signo, en medios dB), y se suelta. Ruido = -110 + IGI + reporte/2. Realtek fija el IGI en `0x32` para medirlo |
| **Ocupación del canal** (CLM) | `0x890`, `0x894`, `0x8b4` bit 16, `0x8d0` | Se pone el período en `0x894` (pasos de 4 µs, hasta 262 ms), se reinicia el bloque (`0x890` bit 8) y se dispara (`0x890` bit 0, de 0 a 1). Cuando `0x8b4` bit 16 avisa que terminó, `0x8d0` dice cuánto de ese tiempo estuvo ocupado el canal |
| **Espectro** (PSD) | `0x808`, `0x8b4` | Una FFT de 128 puntos de lo que entra: se elige el punto en `0x808` bits 9:0, se da un pulso en el bit 22, y `0x8b4` bits 15:0 trae la potencia de ese punto. Antes hay que "taparle los oídos" al receptor (IGI `0x6e`, bloque CCK apagado con `0x800` bit 24, matriz IQ `0xc14`/`0xc1c` en 0) y cortar el bus de 3 hilos con la radio (`0x88c` bits 23:20 = `0xf`); al final, todo vuelve |

Una pista de que el hardware está: la tabla de arranque del 8188E (§4) ya carga los umbrales de
otro medidor del mismo bloque, el histograma de ruido (`0x898` = `0x40302010`, `0x89c` =
`0x00706050`). Una contra: un encabezado de Realtek marca `0x8b4` como "Useless now".

Lo que **no** tiene: la captura cruda de lo que entra al conversor ("LA mode", `0x7c0`) existe
sólo en chips más nuevos (8814A, 8822B, 8197F, 8821C); no hay CSI (la medición fina del canal
que se usa para detectar movimiento); y el 8051 de adentro no tiene documentación ni firmware
alternativo conocido.

`rtl8188eu medidores [canales] [--pasadas N] [--40]` (`src/medidores.rs`) prueba los tres en
cada canal: el ruido con IGI `0x1e` y `0x32`, la ocupación en 100 ms con cuatro sensibilidades
(IGI `0x1e`, `0x28`, `0x32` y `0x3c`), y el espectro (N pasadas de 128 puntos). Con `--40` el
filtro de la radio se abre a 40 MHz mientras se mide el espectro: en el 8188E es `01` en los
bits 11:10 del registro `0x18`, como en `rtl8xxxu`; el `10` del código de Realtek es de chips más
nuevos. La primera vuelta de abajo se hizo con una versión anterior del comando: tres
mediciones de ocupación con la sensibilidad normal, y el espectro también a 40 MHz en el canal 1.

### Lo que dio la prueba (compu A)

**Primera vuelta** (canales 1, 6 y 11, dos pasadas de espectro): **los tres responden**.

- **Ruido**: `0x8f8` cambia de una muestra a otra (de -33 a +24 medios dB) y da entre -69 y
  -80 dBm, bastante por encima del ruido térmico (~-95 dBm en 20 MHz): había unas 160 redes a la
  vista. Pero con IGI `0x1e` y con `0x32` no coincide (unos 7 dB de diferencia): sirve como
  indicio, no como medición exacta.
- **Ocupación**: el chip avisa que terminó a los 105 ms (100 de medición + lo que tarda en
  preguntar), y da 63-73% de tiempo ocupado en los tres canales, con diferencias de una medición
  a otra.
- **Espectro**: los 128 puntos traen valores distintos (de 1 a 149) y el canal 11, el del
  router, tiene más energía (mediana -40,7 contra -43,5 del canal 6). Los dos puntos del centro
  traen **siempre** 418 y 154, en todos los canales y anchos: no es señal, es el residuo de
  continua del receptor (los receptores de conversión directa tienen una "señal" fija en el
  centro). Con el filtro de la radio a 40 MHz la forma no cambió a simple vista.

**Validación** (canales 1 a 13 de a dos, 8 pasadas de espectro, ocupación con 4 sensibilidades):

| Canal | Ocupación con IGI `0x1e` / `0x28` / `0x32` / `0x3c` | Ruido (IGI `0x1e`) | Espectro, mediana |
|---|---|---|---|
| 1 | 66,7 / 70,5 / 46,7 / **30,4**% | -77,2 dBm | -42,0 |
| 3 | 61,9 / 54,7 / 45,0 / 15,7% | -79,3 | -45,6 |
| 5 | 42,6 / 56,9 / 48,6 / 8,5% | -79,5 | -42,9 |
| 7 | 39,6 / 51,8 / 30,7 / 9,7% | -80,5 | -45,6 |
| 9 | 53,2 / 62,0 / 36,3 / 13,0% | -77,9 | -42,4 |
| 11 | 58,3 / 67,6 / 51,3 / **26,4**% | -76,8 | **-39,1** |
| 13 | 37,9 / 41,6 / 22,0 / 12,7% | **-85,2** | **-49,0** |

- **La ocupación mide lo que dice.** Al bajarle la sensibilidad (IGI más alto) baja en los
  siete canales, mucho: el 5 pasa de 56,9% a 8,5%. O sea, cuenta el tiempo en que hay señal por
  encima del umbral. Con sólo las señales fuertes (`0x3c`), los más ocupados son el 1 y el 11
  (las redes más fuertes a la vista están ahí) y los del medio quedan bajos.
  Un detalle: en seis de siete canales da **menos** con la sensibilidad máxima (`0x1e`) que con
  `0x28`. Puede ser lo mismo del bonus (§9): con demasiada ganancia las señales fuertes saturan y
  el detector las pierde.
- **El ruido** ordena igual (el 13 es el más tranquilo, el 11 el más ruidoso), pero el valor
  absoluto depende de la ganancia: con IGI `0x32` da 3 a 15 dB más que con `0x1e`.
- **El espectro**: el nivel general de cada canal coincide con los otros dos medidores (el 13
  muy por debajo de todos, el 11 arriba). Pero **el detalle por frecuencia no se pudo validar**:
  la misma frecuencia vista desde dos canales vecinos no da lo mismo (correlación cerca de 0,
  supusiera la FFT 20, 40 u 80 MHz). La causa: cada punto se mide 12 ms después del anterior (son
  4 control transfers por punto) y el WiFi va a ráfagas; con 8 pasadas, el detalle es ruido.
  Además, los puntos justo arriba del centro dan siempre menos que el resto, otro artefacto del
  receptor.

**En uso**: `rtl8188eu interfaz` y `rtl8188eu panel` miden la ocupación mientras escuchan. Al llegar a
cada canal se dispara una medición (`0x890` bit 0, de 0 a 1) que dura la estadía menos 15 ms, y antes
de saltar se lee (`0x8b4` bit 16 y `0x8d0`): 4 control transfers por salto, menos de 1 ms en la compu
B. Si no terminó, se descarta (con 15 ms de margen no pasó nunca). La recepción no se frena: el chip
mide solo. La orden `ocupacion` del socket da el promedio por canal desde la vez anterior, el panel
muestra el de las últimas 20 mediciones, y el resumen de cada minuto el acumulado. Si la medición
falla, el driver deja de medirla y sigue escuchando. Un minuto en la compu B: canal 1 48%, 6 36%, 11
41%, 13 20%, el resto entre 26 y 41%; 151 tramas por segundo, 0 errores USB, saltos de 0,4 ms (igual
que sin medir).

**Conclusión**: el medidor que sirve ya es la **ocupación del canal**: dice qué parte del tiempo
hay señal, en 100 ms y sin transmitir. Sirve para elegir el canal de un router, y un canal ocupado
casi todo el tiempo pero sin tramas legibles puede ser un inhibidor (jammer; no se probó). El ruido
sirve para comparar canales. El espectro necesita más: muchas más pasadas por canal, o una
señal conocida para calibrar la escala de frecuencia (un microondas prendido emite cerca de
2450-2460 MHz).
