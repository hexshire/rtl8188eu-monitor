#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only
"""Prueba el programa de punta a punta, en Linux y como root.

    sudo python3 scripts/probar.py target/release/rtl8188eu             # sin la antena
    sudo python3 scripts/probar.py target/release/rtl8188eu --antena    # con la antena, ~2 minutos

Sin la antena usa tramas inventadas (`panel --demo` e `interfaz-sin-antena`): es lo que corre en
GitHub con cada cambio. Con la antena escucha de verdad. No muestra nombres de redes ni direcciones,
así que el resultado se puede pegar en un issue.

End-to-end test. Without the adapter it uses made-up frames; with --antena it listens for real. The
output has no network names or addresses, so it's safe to paste in an issue.
"""
import http.client
import json
import os
import re
import signal
import socket
import struct
import subprocess
import sys
import time
import zlib

PUERTO = 8199
INTERFAZ = "rtlprueba0"
CONTROL = "/run/rtl8188eu-prueba.sock"
fallas = 0


def revisar(bien, texto):
    global fallas
    fallas += not bien
    print(f"  {'bien ' if bien else 'FALLA'}  {texto}", flush=True)


def esperar(condicion, segundos):
    """Lo que devuelva `condicion` apenas sea verdadero, o None si se acaba el tiempo."""
    fin = time.monotonic() + segundos
    while time.monotonic() < fin:
        valor = condicion()
        if valor:
            return valor
        time.sleep(0.2)
    return None


class Programa:
    """El programa corriendo, con la salida a un archivo. Al salir del `with` se lo termina bien."""

    def __init__(self, *args):
        self.log = open("/run/rtl8188eu-prueba.log", "w+")
        self.p = subprocess.Popen([BINARIO, *args], stdout=self.log, stderr=subprocess.STDOUT)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.p.send_signal(signal.SIGTERM)
        try:
            codigo = self.p.wait(30)
        except subprocess.TimeoutExpired:
            self.p.kill()
            codigo = "no terminó"
        revisar(codigo == 0, f"termina bien al pedírselo (código {codigo})")
        if codigo != 0:
            self.log.seek(0)
            print("   ", sin_datos(self.log.read()[-1500:]).replace("\n", "\n    "))


def sin_datos(texto):
    """Tapa direcciones MAC, nombres de red y números de serie."""
    texto = re.sub(r"(?i)\b(?:[0-9a-f]{2}:){5}[0-9a-f]{2}\b", "xx:xx:xx:xx:xx:xx", texto)
    texto = re.sub(r"\bwlx[0-9a-f]{12}\b", "wlx…", texto)
    texto = re.sub(r"serie .*", "serie …", texto)
    return re.sub(r'(beacon|respuesta|busca).*"', r'\1 "…"', texto)


def pedir(metodo, ruta, cuerpo=None, **encabezados):
    c = http.client.HTTPConnection("127.0.0.1", PUERTO, timeout=3)
    try:
        c.request(metodo, ruta, cuerpo, {k.replace("_", "-"): v for k, v in encabezados.items()})
        r = c.getresponse()
        return r.status, r.read().decode()
    except OSError:
        return 0, ""
    finally:
        c.close()


def estado():
    codigo, texto = pedir("GET", "/api/estado")
    return json.loads(texto) if codigo == 200 else None


def probar_panel(antena):
    print("panel" if antena else "panel --demo")
    with Programa("panel", "1-13", "--puerto", str(PUERTO), *([] if antena else ["--demo"])):
        e = esperar(estado, 30)
        revisar(bool(e), "la página contesta")
        if not e:
            return
        if antena:
            time.sleep(24)
            sueltas = tareas_de_rtl8xxxu(6)
            if sueltas is not None:
                revisar(sueltas == 0, f"rtl8xxxu soltó la antena sin dejar tareas corriendo ({sueltas})")
        else:
            time.sleep(8)
        e = estado()
        revisar(e["modo"] == ("antena" if antena else "demo"), f"modo {e['modo']}: {e['equipo']}")
        revisar(e["tramas"] > 50, f"{e['tramas']} tramas en {e['segundos']} s")
        mal = 100 * e["crc_mal"] / max(e["tramas"], 1)
        revisar(mal < 80, f"{mal:.0f}% llegaron dañadas")
        revisar(len(e["redes"]) > 0, f"{len(e['redes'])} redes cerca")
        con_senal = [r["senal"] for r in e["redes"] if r["senal"] is not None]
        revisar(con_senal and all(-110 <= s <= 10 for s in con_senal),
                f"señales entre {min(con_senal, default=0)} y {max(con_senal, default=0)} dBm")
        medidos = dict(e["ocupacion"])
        revisar(len(medidos) == 13 and all(0 <= p <= 100 for p in medidos.values()),
                "ocupación de los 13 canales: " + " ".join(f"{c}={p:.0f}%" for c, p in medidos.items()))
        revisar(e["errores_usb"] == 0, f"{e['errores_usb']} errores USB, {e['desbordes']} desbordes, "
                f"{e['salto_ms']} ms por salto")

        revisar(pedir("POST", "/api/orden", "canal 6")[0] == 403, "un cambio sin el encabezado del panel se rechaza")
        revisar(pedir("GET", "/", Host="otro.example")[0] == 403, "un pedido a otro nombre se rechaza")
        revisar(pedir("POST", "/api/orden", "canal 6", X_Panel="1")[0] == 200, "acepta quedarse en el canal 6")
        e = esperar(lambda: (lambda x: x if x and x["canales"] == [6] and x["ocupacion"] else None)(estado()), 8)
        revisar(bool(e) and [c for c, _ in e["ocupacion"]] == [6], "y se queda, midiendo sólo ése")
        if e:
            antes = e["tramas"]
            pedir("POST", "/api/orden", "ms 500", X_Panel="1")
            time.sleep(3)
            e = estado()
            revisar(e["ms"] == 500 and e["tramas"] > antes and bool(e["ocupacion"]),
                    "cambiar el tiempo por canal no lo frena")


def tareas_de_rtl8xxxu(segundos):
    """Cuántas tareas corrió rtl8xxxu mientras la antena la tenemos nosotros. Tiene que ser 0: si no, le quedó
    una suelta trabajando sobre memoria que ya devolvió (docs/NOTAS.md §1). None si el kernel no deja mirarlo."""
    carpeta = "/sys/kernel/tracing/instances/rtl8188eu-prueba"
    try:
        os.mkdir(carpeta)
    except OSError:
        return None
    try:
        evento = f"{carpeta}/events/workqueue/workqueue_execute_start/enable"
        for valor, espera in (("1", segundos), ("0", 0)):
            with open(evento, "w") as f:
                f.write(valor)
            time.sleep(espera)
        with open(f"{carpeta}/trace") as f:
            return sum("rtl8xxxu" in renglon for renglon in f)
    except OSError:
        return None
    finally:
        os.rmdir(carpeta)


def avisos_del_kernel():
    """Cuántos avisos graves lleva el kernel desde que arrancó."""
    r = subprocess.run(["dmesg"], capture_output=True, text=True)
    return len(re.findall(r"WARNING: CPU|BUG: |Oops: ", r.stdout))


def radiotap(p):
    """(frecuencia, banderas, trama) de un paquete con encabezado radiotap."""
    _, _, largo, presentes = struct.unpack_from("<BBHI", p)
    i, mhz, banderas = 8, None, 0
    for bit, (alineado, tamano) in enumerate([(8, 8), (1, 1), (1, 1), (2, 4)]):
        if presentes >> bit & 1:
            i += -i % alineado
            if bit == 1:
                banderas = p[i]
            if bit == 3:
                mhz = struct.unpack_from("<H", p, i)[0]
            i += tamano
    return mhz, banderas, p[largo:]


def leer_interfaz(s, segundos):
    """Cuenta lo que llega: tramas, sanas con el FCS bien, dañadas, y en qué frecuencias."""
    n = {"tramas": 0, "sanas": 0, "fcs_bien": 0, "mhz": set()}
    fin = time.monotonic() + segundos
    while time.monotonic() < fin:
        try:
            p = s.recv(65536)
        except TimeoutError:
            continue
        mhz, banderas, trama = radiotap(p)
        n["tramas"] += 1
        n["mhz"].add(mhz)
        if not banderas & 0x40:  # 0x40 = "llegó dañada"
            n["sanas"] += 1
            n["fcs_bien"] += zlib.crc32(trama[:-4]) == struct.unpack("<I", trama[-4:])[0]
    return n


def orden(*palabras):
    r = subprocess.run([BINARIO, "orden", "--control", CONTROL, *palabras], capture_output=True, text=True)
    return r.stdout.strip() or r.stderr.strip()


def probar_interfaz(antena):
    comando = "interfaz" if antena else "interfaz-sin-antena"
    print(comando)
    carpeta = f"/sys/class/net/{INTERFAZ}"
    with Programa(comando, "1,6,11", "--nombre", INTERFAZ, "--control", CONTROL):
        tipo = esperar(lambda: os.path.exists(carpeta) and open(f"{carpeta}/type").read().strip(), 30)
        revisar(tipo == "803", f"crea {INTERFAZ}, de tipo 802.11 con radiotap")
        if not tipo:
            return
        s = socket.socket(socket.AF_PACKET, socket.SOCK_RAW, socket.htons(3))
        s.bind((INTERFAZ, 0))
        s.settimeout(0.5)
        if antena:
            leer_interfaz(s, 5)  # que termine de arrancar
        n = leer_interfaz(s, 15 if antena else 3)
        revisar(n["tramas"] > 5, f"entrega tramas: {n['tramas']}")
        revisar(n["sanas"] > 0 and n["fcs_bien"] == n["sanas"], f"{n['fcs_bien']} de {n['sanas']} sanas con el FCS bien")
        revisar(n["mhz"] == {2412, 2437, 2462}, f"salta entre {sorted(n['mhz'])} MHz")
        r = orden("canal", "6")
        revisar(r == "ok: canal 6", f"orden «canal 6»: {r}")
        leer_interfaz(s, 1)  # lo que ya estaba en camino
        n = leer_interfaz(s, 3)
        revisar(n["tramas"] > 0 and n["mhz"] == {2437}, f"y se queda ahí: {sorted(n['mhz'])} MHz, {n['tramas']} tramas")
        r = orden("ocupacion")
        revisar(r.startswith("ok: "), f"orden «ocupacion»: {r}")
        s.close()
    revisar(not os.path.exists(carpeta) and not os.path.exists(CONTROL), "al terminar, la interfaz y el socket desaparecen")


def pausa():
    """Entre una toma y la otra, que el kernel termine de armar la antena que le devolvimos."""
    time.sleep(5)


def probar_antena():
    print("info")
    r = subprocess.run([BINARIO, "info"], capture_output=True, text=True)
    print("    " + sin_datos(r.stdout + r.stderr).strip().replace("\n", "\n    "))
    revisar(r.returncode == 0, "reconoce la antena y le carga el firmware")
    pausa()
    print("escuchar")
    r = subprocess.run([BINARIO, "escuchar", "1-13", "15", "--resumen"], capture_output=True, text=True)
    resumen = [x for x in r.stdout.splitlines() if " tramas en " in x][-1:] or ["no mostró el resumen"]
    print(f"    {resumen[0]}")
    revisar(r.returncode == 0 and "desacuerdos 0;" in resumen[0], "el CRC del chip y el nuestro coinciden siempre")
    pausa()


def driver_del_kernel():
    """¿El kernel volvió a tomar la antena? (Alguna interfaz USB de Realtek con rtl8xxxu atado.)"""
    base = "/sys/bus/usb/drivers/rtl8xxxu"
    return os.path.isdir(base) and [x for x in os.listdir(base) if ":" in x]


def main():
    global BINARIO
    args = [a for a in sys.argv[1:] if a != "--antena"]
    antena = "--antena" in sys.argv
    if len(args) != 1 or not sys.platform.startswith("linux") or os.geteuid() != 0:
        sys.exit(__doc__)
    BINARIO = os.path.abspath(args[0])
    print(f"Linux {os.uname().release} {os.uname().machine}")
    avisos = avisos_del_kernel()
    if antena:
        probar_antena()
    probar_panel(antena)
    if antena:
        pausa()
    probar_interfaz(antena)
    if antena:
        revisar(bool(esperar(driver_del_kernel, 20)), "el kernel (rtl8xxxu) volvió a tomar la antena")
        revisar(avisos_del_kernel() == avisos, "el kernel no dio ningún aviso nuevo")
    print(f"\n{'TODO BIEN' if not fallas else f'{fallas} FALLAS'}")
    sys.exit(bool(fallas))


main()
