// SPDX-License-Identifier: GPL-2.0-only
// Derivado del driver rtl8xxxu de Linux:
//   Copyright (c) 2014 - 2017 Jes Sorensen <Jes.Sorensen@gmail.com>
//   Partes: Copyright (c) 2007 - 2011 Realtek Corporation. All rights reserved.
//! El mapa de registros del RTL8188E que usa este driver. Cada constante lleva al lado el nombre
//! que tiene en el kernel (`regs.h` de rtl8xxxu), para poder ir a comparar.
//!
//! El chip tiene un solo espacio de direcciones de 16 bits, y se lee y escribe con control
//! transfers (docs/NOTAS.md §2). Las zonas:
//!   0x0000-0x00ff  sistema: energía, relojes, reset, eFuse, el microcontrolador 8051
//!   0x0100-0x02ff  DMA y memoria de paquetes (las colas entre USB y la radio)
//!   0x0400-0x07ff  el MAC: cómo arma, filtra y responde tramas 802.11
//!   0x0800-0x0fff  el baseband (PHY): el procesamiento de la señal
//!   0x1000-0x1fff  ventana para cargar el firmware
//!   0xfe00-0xfeff  la parte USB del chip

// ---- Sistema -------------------------------------------------------------------------------

/// REG_SYS_ISO_CTRL: aislación entre los bloques del chip (para apagarlos sin que se afecten).
pub const SYS_ISO_CTRL: u16 = 0x0000;
pub const ISO_PWC_EV12V: u16 = 1 << 15; // la alimentación de 1,2 V del eFuse

/// REG_SYS_FUNC (16 bits): qué bloques del chip están prendidos / fuera de reset.
pub const SYS_FUNC: u16 = 0x0002;
pub const FUNC_BBRSTB: u16 = 1 << 0; // baseband fuera de reset
pub const FUNC_BB_GLB_RSTN: u16 = 1 << 1; // baseband: reset global
pub const FUNC_USBA: u16 = 1 << 2; // USB, parte analógica
pub const FUNC_USBD: u16 = 1 << 4; // USB, parte digital
pub const FUNC_CPU: u16 = 1 << 10; // el microcontrolador 8051 (donde corre el firmware)
pub const FUNC_ELDR: u16 = 1 << 12; // el cargador del eFuse
pub const FUNC_DIO_RF: u16 = 1 << 13; // la interfaz digital con la radio

/// REG_APS_FSMCO (32 bits): la máquina de estados de energía.
pub const APS_FSMCO: u16 = 0x0004;
pub const FSMCO_MAC_ENABLE: u32 = 1 << 8; // "prendé el MAC" (el chip lo baja solo al terminar)
pub const FSMCO_HW_SUSPEND: u32 = 1 << 11;
pub const FSMCO_PCIE: u32 = 1 << 12;
pub const FSMCO_HW_POWERDOWN: u32 = 1 << 15;
pub const FSMCO_ENERGIA_LISTA: u32 = 1 << 17; // "power ready"

/// REG_SYS_CLKR: relojes.
pub const SYS_CLKR: u16 = 0x0008;
pub const CLK_ANA8M: u16 = 1 << 1;
pub const CLK_LOADER: u16 = 1 << 5;
pub const CLK_MAC: u16 = 1 << 11;

pub const RSV_CTRL: u16 = 0x001c; // REG_RSV_CTRL
/// REG_RF_CTRL: prender la radio y sacarla de reset.
pub const RF_CTRL: u16 = 0x001f;
pub const RF_PRENDIDA: u8 = 0x07; // RF_ENABLE | RF_RSTB | RF_SDMRSTB

pub const LPLDO_CTRL: u16 = 0x0023; // REG_LPLDO_CTRL: regulador de bajo consumo
/// REG_AFE_XTAL_CTRL: el cristal (el oscilador de referencia de 40 MHz).
pub const AFE_XTAL_CTRL: u16 = 0x0024;
/// Los dos campos del "crystal cap" (capacitor de ajuste fino del cristal), bits 22:17 y 16:11.
pub const XTAL_CAP_MASCARA: u32 = (0x3f << 17) | (0x3f << 11);

/// REG_EFUSE_CTRL: la ventanilla para leer el eFuse byte por byte.
pub const EFUSE_CTRL: u16 = 0x0030;
pub const GPIO_MUXCFG: u16 = 0x0040; // REG_GPIO_MUXCFG
pub const GPIO_IO_SEL: u16 = 0x0042;
pub const GPIO_PIN_CTRL: u16 = 0x0044;
pub const GPIO_INTM: u16 = 0x0048;
/// REG_LEDCFG2: el LED y, bit 7, quién maneja la llave de antena.
pub const LEDCFG2: u16 = 0x004e;
pub const LEDCFG2_DPDT: u8 = 1 << 7;
pub const PAD_CTRL1: u16 = 0x0064;

/// REG_MCU_FW_DL: carga y arranque del firmware del 8051.
pub const MCU_FW_DL: u16 = 0x0080;
pub const FW_DL_HABILITADA: u32 = 1 << 0; // MCU_FW_DL_ENABLE: la ventana 0x1000 escribe en la RAM del 8051
pub const FW_DL_LISTA: u32 = 1 << 1; // MCU_FW_DL_READY
pub const FW_CHECKSUM_OK: u32 = 1 << 2; // MCU_FW_DL_CSUM_REPORT
pub const FW_ARRANCO: u32 = 1 << 6; // MCU_WINT_INIT_READY: el firmware avisa que arrancó
pub const FW_EN_RAM: u32 = 1 << 7; // MCU_FW_RAM_SEL: hay un firmware corriendo desde RAM

pub const HIMR0: u16 = 0x00b0; // máscaras de interrupción (qué eventos avisar)
pub const HISR0: u16 = 0x00b4; // estado de interrupción (qué pasó)
pub const HIMR1: u16 = 0x00b8;
pub const HISR1: u16 = 0x00bc;
pub const HISR1_RX_DESBORDE: u32 = 1 << 8; // IMR1_RXFOVW: se llenó la memoria de recepción
pub const HISR1_RX_ERROR: u32 = 1 << 10; // IMR1_RXERR

/// REG_EFUSE_ACCESS: hay que escribir 0x69 para poder leer el eFuse.
pub const EFUSE_ACCESS: u16 = 0x00cf;

/// REG_SYS_CFG: identidad del chip. Bits 15:12 = versión ("cut": 0 = A, 3 = D...),
/// bit 19 = fábrica (0 TSMC, 1 UMC), bit 23 = chip de prueba.
pub const SYS_CFG: u16 = 0x00f0;

// ---- DMA y memoria de paquetes ------------------------------------------------------------

/// REG_CR: qué motores están prendidos (DMA de USB, DMA interno, MAC TX/RX...).
pub const CR: u16 = 0x0100;
pub const CR_MAC_TX: u16 = 1 << 6;
pub const CR_MAC_RX: u16 = 1 << 7;
/// Todo lo que prende el kernel al encender, menos MAC_TX/MAC_RX (que van después, docs/NOTAS.md §4):
/// HCI_TXDMA | HCI_RXDMA | TXDMA | RXDMA | PROTOCOL | SCHEDULE | SECURITY | CALTIMER.
pub const CR_ENCENDIDO: u16 = 0x063f;

/// REG_MSR: el tipo de enlace de cada puerto (bits 1:0 del puerto 0): 0 = ninguno, 1 = ad hoc,
/// 2 = estación, 3 = AP. Con "ninguno" el chip no manda beacons por su cuenta.
pub const MSR: u16 = 0x0102;
pub const PBP: u16 = 0x0104; // tamaño de las "páginas" de la memoria de paquetes
pub const TRXDMA_CTRL: u16 = 0x010c; // qué cola de TX va a qué endpoint; bit 2 = juntar RX
pub const TRXDMA_RX_JUNTAR: u8 = 1 << 2;
pub const TRXFF_BNDY: u16 = 0x0114; // límite entre memoria de TX y de RX
pub const K32_CTRL: u16 = 0x0194; // REG_32K_CTRL
pub const HMTFR: u16 = 0x01cc; // mensajes de la compu al firmware
pub const LLT_INIT: u16 = 0x01e0; // la tabla de páginas encadenadas de TX
pub const RQPN: u16 = 0x0200; // cuántas páginas tiene cada cola de TX
pub const TDECTRL: u16 = 0x0208;
pub const TXDMA_OFFSET_CHK: u16 = 0x020c;
pub const RQPN_NPQ: u16 = 0x0214;
pub const RXPKT_NUM: u16 = 0x0284;

// ---- MAC -------------------------------------------------------------------------------------

pub const TXPKTBUF_BCNQ_BDNY: u16 = 0x0424;
pub const TXPKTBUF_MGQ_BDNY: u16 = 0x0425;
pub const TXPKTBUF_WMAC_LBK_BF_HD: u16 = 0x045d;
pub const MAX_AGGR_NUM: u16 = 0x04ca;
pub const EARLY_MODE_CONTROL: u16 = 0x04d0;
pub const TX_REPORT_CTRL: u16 = 0x04ec;
/// REG_TXPAUSE: frena las colas de transmisión (0xff = todas frenadas).
pub const TXPAUSE: u16 = 0x0522;
/// REG_BEACON_CTRL: bit 4 = no ajustar nuestro reloj (TSF) con los beacons que se oyen.
pub const BEACON_CTRL: u16 = 0x0550;
pub const BEACON_NO_AJUSTAR_TSF: u16 = 0x1010; // BEACON_DISABLE_TSF_UPDATE en los dos puertos
pub const BEACON_FUNCION: u8 = 1 << 3; // BEACON_FUNCTION_ENABLE: en estos chips hace contar al TSF
pub const DUAL_TSF_RST: u16 = 0x0553;
/// REG_TSFTR (64 bits): el reloj del chip, en microsegundos. Cada trama recibida trae los 32 bits
/// de abajo del momento en que empezó a llegar.
pub const TSFTR: u16 = 0x0560;
pub const SCH_TX_CMD: u16 = 0x05f8;
/// REG_BW_OPMODE: bit 2 = trabajar en 20 MHz.
pub const BW_OPMODE: u16 = 0x0603;
pub const BW_OPMODE_20MHZ: u8 = 1 << 2;

/// REG_RCR (32 bits): el filtro de recepción. Ver `RCR_ESCUCHAR_TODO`.
pub const RCR: u16 = 0x0608;
pub const RCR_AAP: u32 = 1 << 0; // aceptar unicast a cualquier dirección (no sólo a la nuestra)
pub const RCR_APM: u32 = 1 << 1; // aceptar unicast a nuestra dirección
pub const RCR_AM: u32 = 1 << 2; // aceptar multicast
pub const RCR_AB: u32 = 1 << 3; // aceptar broadcast
pub const RCR_APWRMGT: u32 = 1 << 5; // aceptar tramas de ahorro de energía
pub const RCR_ACRC32: u32 = 1 << 8; // aceptar tramas con CRC malo (marcadas en el descriptor)
pub const RCR_AICV: u32 = 1 << 9; // aceptar tramas con error de descifrado
pub const RCR_ADF: u32 = 1 << 11; // aceptar todas las de datos
pub const RCR_ACF: u32 = 1 << 12; // aceptar todas las de control
pub const RCR_AMF: u32 = 1 << 13; // aceptar todas las de gestión
pub const RCR_HTC_LOC_CTRL: u32 = 1 << 14;
pub const RCR_APP_PHYSTS: u32 = 1 << 28; // adjuntar el estado del PHY (señal, AGC...) a cada trama
pub const RCR_APP_FCS: u32 = 1 << 31; // dejar el FCS (el CRC de 4 bytes) al final de la trama

/// El filtro de este driver: todo, incluso lo dañado, con estado del PHY y FCS. Lo que NO
/// tiene: RCR_CHECK_BSSID_* (sólo tramas de "nuestra" red), que es lo que usa una placa normal.
pub const RCR_ESCUCHAR_TODO: u32 = RCR_AAP
    | RCR_APM
    | RCR_AM
    | RCR_AB
    | RCR_APWRMGT
    | RCR_ACRC32
    | RCR_AICV
    | RCR_ADF
    | RCR_ACF
    | RCR_AMF
    | RCR_HTC_LOC_CTRL
    | RCR_APP_PHYSTS
    | RCR_APP_FCS;

/// REG_RX_DRVINFO_SZ: cuánto "drvinfo" (estado del PHY) adjuntar a cada trama, en unidades de 8 bytes.
pub const RX_DRVINFO_SZ: u16 = 0x060f;
/// REG_MACID: nuestra dirección MAC. El chip contesta ACK sólo a tramas dirigidas a ella.
pub const MACID: u16 = 0x0610;
/// REG_MAR: filtro de multicast (64 bits, todos en 1 = aceptar todo).
pub const MAR: u16 = 0x0620;
pub const CAM_CMD: u16 = 0x0670; // la tabla de claves de cifrado
/// REG_RXFLTMAP0/1/2: un bit por subtipo de trama de gestión / control / datos.
pub const RXFLTMAP0: u16 = 0x06a0;
pub const RXFLTMAP1: u16 = 0x06a2;
pub const RXFLTMAP2: u16 = 0x06a4;

// ---- Baseband (PHY) --------------------------------------------------------------------------

/// REG_FPGA0_RF_MODE: bit 0 = 40 MHz, bit 24 = bloque CCK prendido, bit 25 = bloque OFDM prendido.
pub const FPGA0_RF_MODE: u16 = 0x0800;
pub const RF_MODE_40MHZ: u32 = 1 << 0;
pub const RF_MODE_CCK_OFDM: u32 = (1 << 24) | (1 << 25);
/// REG_FPGA0_XA_HSSI_PARM1/2: la interfaz serie con la radio, camino A.
pub const HSSI_PARM1: u16 = 0x0820;
pub const HSSI_PARM1_PI: u32 = 1 << 8; // la lectura sale por "PI" en vez de "SI"
pub const HSSI_PARM2: u16 = 0x0824;
pub const HSSI_DIRECCION: u32 = 0x7f80_0000; // bits 30:23 = registro de la radio a leer
pub const HSSI_FLANCO_LECTURA: u32 = 1 << 31; // el flanco que dispara la lectura
pub const HSSI_3WIRE_LARGOS: u32 = 0x0c00; // FPGA0_HSSI_3WIRE_ADDR_LEN | _DATA_LEN
pub const HSSI_CCK_ALTA_POTENCIA: u32 = 1 << 9;
/// REG_FPGA0_XA_LSSI_PARM: escribir acá = escribir un registro de la radio (dirección << 20 | dato).
pub const LSSI_PARM: u16 = 0x0840;
pub const RF_INT_OE: u16 = 0x0860; // REG_FPGA0_XA_RF_INT_OE
/// REG_FPGA0_XAB_RF_SW_CTRL: quién maneja las llaves de la antena (TX/RX) y el amplificador.
pub const RF_SW_CTRL: u16 = 0x0870;
pub const RF_SW_RFENV: u16 = 1 << 4;
pub const LSSI_LECTURA: u16 = 0x08a0; // REG_FPGA0_XA_LSSI_READBACK
pub const HSPI_LECTURA: u16 = 0x08b8; // REG_HSPI_XA_READBACK
pub const FPGA1_RF_MODE: u16 = 0x0900;
/// REG_OFDM0_TRX_PATH_ENABLE: qué caminos de la radio usa el OFDM (bits 0-3 RX, 4-7 TX).
pub const OFDM0_TRX_PATH: u16 = 0x0c04;
pub const OFDM_SOLO_RX_A: u32 = 0x01; // OFDM_RF_PATH_RX_A, sin ningún camino de TX
/// REG_OFDM0_XA_AGC_CORE1: bits 6:0 = IGI, la ganancia con la que la radio espera cada trama.
pub const OFDM0_AGC_CORE1: u16 = 0x0c50;
pub const IGI_MASCARA: u32 = 0x7f;
pub const OFDM1_LSTF: u16 = 0x0d00;

// ---- Medidores escondidos (ver medidores.rs; nombres de phydm, el código de Realtek) ---------

/// REG_FPGA0_TX_GAIN_STAGE: el bit 25 congela el "reporte de potencia en reposo" para leerlo.
pub const FPGA0_TX_GAIN_STAGE: u16 = 0x080c;
pub const CONGELAR_REPOSO: u32 = 1 << 25;
/// rFPGA0_PSDFunction: bits 9:0 = qué punto de la FFT medir, bit 22 = disparar la medición.
pub const PSD_FUNCION: u16 = 0x0808;
pub const PSD_TONO: u32 = 0x3ff;
pub const PSD_DISPARAR: u32 = 1 << 22;
/// rFPGA0_AnalogParameter4: bits 23:20 = 0xf cortan el "3-wire" (el bus que maneja la radio).
pub const FPGA0_ANALOG4: u16 = 0x088c;
pub const TRES_HILOS_CORTADO: u32 = 0x00f0_0000;
/// Control de las mediciones de canal (CCX): bit 0 = disparar la de ocupación (CLM),
/// bit 8 = reiniciar el bloque, bits 2:0 = qué mediciones están andando.
pub const CCX_CONTROL: u16 = 0x0890;
pub const CCX_DISPARAR_CLM: u32 = 1 << 0;
pub const CCX_REINICIAR: u32 = 1 << 8;
/// Bits 15:0 = cuánto dura la medición de ocupación, en pasos de 4 µs.
pub const CLM_PERIODO: u16 = 0x0894;
/// rFPGA0_PSDReport: bits 15:0 = la potencia medida en el punto pedido; bit 16 = "la medición
/// de ocupación terminó".
pub const PSD_REPORTE: u16 = 0x08b4;
pub const CLM_LISTO: u32 = 1 << 16;
/// Bits 15:0 = cuánto tiempo estuvo ocupado el canal, en pasos de 4 µs.
pub const CLM_RESULTADO: u16 = 0x08d0;
/// Byte 0 = la potencia que entra cuando no llega ninguna trama, en medios dB con signo.
pub const POTENCIA_EN_REPOSO: u16 = 0x08f8;
/// REG_OFDM0_XA/XB_RX_IQ_IMBALANCE: la matriz de corrección IQ. En 0, el OFDM no detecta nada.
pub const OFDM0_RX_IQ_A: u16 = 0x0c14;
pub const OFDM0_RX_IQ_B: u16 = 0x0c1c;
/// FPGA0_RF_MODE bit 24: el bloque CCK (sin él, no se detectan tramas de 1-11 Mbit/s).
pub const RF_MODE_CCK: u32 = 1 << 24;
pub const LSTF_TX_CONTINUO: u32 = 0x7000_0000; // modos de prueba de transmisión continua

// ---- Radio (registros del chip RF, por la interfaz serie) -----------------------------------

pub const RF_AC: u8 = 0x00; // modo de la radio (0 = apagada)
/// RF6052_REG_MODE_AG: bits 9:0 = canal, bits 11:10 = ancho (11 = 20 MHz), bit 15 = calibrar LC.
pub const RF_CANAL: u8 = 0x18;
pub const RF_CANAL_MASCARA: u32 = 0x3ff;
pub const RF_ANCHO_MASCARA: u32 = 0x0c00;
pub const RF_ANCHO_20MHZ: u32 = 0x0c00;
pub const RF_CALIBRAR_LC: u32 = 0x08000;

// ---- USB -------------------------------------------------------------------------------------

pub const USB_SPECIAL_OPTION: u16 = 0xfe55;
pub const USB_JUNTAR: u8 = 1 << 3; // USB_SPEC_USB_AGG_ENABLE: varias tramas por transferencia
pub const USB_INT_POR_BULK: u8 = 1 << 4; // los avisos de interrupción llegan por el bulk IN
pub const USB_HRPWM: u16 = 0xfe58;
/// La "ventanilla" de escritura de firmware: 4 KB que se mapean a una página de la RAM del 8051.
pub const FW_VENTANA: u16 = 0x1000;
