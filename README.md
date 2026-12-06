# 

## Bare-Metal Rust Client

> 

A bare-metal (`#![no_std]`), asynchronous Siemens S7comm client running on an **ESP32-S3** using **Embassy** (`esp-hal`, `esp-rtos`, `esp-radio`, and `embassy-net`).

It includes a custom `no_std` + `async` port of **Rust7** (originally by Davide Nardella) built on `embedded-io-async`, allowing direct communication with **Siemens LOGO!** (0BA8 / 8.3 / 8.4) and **S7-1200 / S7-1500 / S7-300** PLCs over Wi-Fi without FreeRTOS or `std`.

---

## Features

- **100% `no_std` & Zero-Heap S7 Protocol Layer:** Uses stack-allocated buffers and `embedded-io-async` (`Read` + `Write`).
- **Async Networking with Embassy:** Runs natively on `embassy_net::tcp::TcpSocket` over port `102` (RFC 1006 ISO-on-TCP).
- **Siemens LOGO! VM Support:** Reads and writes digital bits (`V1246.0`, `V1246.1`) and 16-bit signed analog words (`VW1118`) via `DB1`.
- **Automatic Reconnection:** Recovers cleanly if Wi-Fi drops or the PLC closes the TCP connection.
- **Compile-Time Wi-Fi Credentials:** Configure `SSID` and `PASSWORD` via environment variables at build time without hardcoding secrets.

---

## Project Structure

```text
rust7_no_std/
├── Cargo.toml
├── README.md
└── src/
    ├── lib.rs              # Exposes the no_std rust7_no_std module
    ├── client.rs           # Async no_std Siemens S7 protocol client
    └── bin/
        └── main.rs         # ESP32-S3 Wi-Fi, Embassy-net, and PLC R/W loop
```

---

## Prerequisites

1. **Rust ESP Toolchain:** Installed via [`espup`](https://github.com/esp-rs/espup) (Xtensa target `xtensa-esp32s3-none-elf`).
2. **Flasher / Monitor:** [`espflash`](https://github.com/esp-rs/espflash) (`cargo install espflash`).
3. **2.4 GHz Wi-Fi Network:** ESP32-S3 supports 2.4 GHz Wi-Fi on the same subnet as your PLC.

---

## Siemens PLC / LOGO! Configuration

### For Siemens LOGO! (LOGO! Soft Comfort)

1. Open **Network Project** (or **Tools -> Ethernet Connections**).
2. Right-click your LOGO! device and add a **Server Connection -> S7 Connection**.
3. Check **"Accept all connection requests"** (or set Local TSAP `02.00` and Remote TSAP `01.00`).
4. Map your blocks to Variable Memory (`VM`):
   - **Digital 1:** `V1246.0` (`DB1`, Byte `1246`, Bit `0`)
   - **Digital 2:** `V1246.1` (`DB1`, Byte `1246`, Bit `1`)
   - **Analog 1:** `VW1118` (`DB1`, Byte `1118..1119`, signed 16-bit `INT`)
   - *Note:* Use **Network Inputs (`NI` / `NAI`)** for addresses written by the ESP32 so the LOGO! scan cycle does not overwrite them.

### For Siemens S7-1200 / S7-1500 (TIA Portal)

1. Go to **CPU Properties -> Protection & Security -> Connection mechanisms** and enable **"Permit access with PUT/GET communication from remote partner"**.
2. In your Data Block (`DB1`) properties, uncheck **"Optimized block access"**.

---

## Building and Flashing

Activate your ESP toolchain environment (if not already active in your shell):

```bash
. ~/export-esp.sh
```

Set the target PLC IP address (`PLC_IP`) in `src/bin/main.rs` (default: `192.168.0.2`), then compile, flash, and open the serial monitor by passing your Wi-Fi credentials at build time:

```bash
SSID="YourWiFiSSID" PASSWORD="YourWiFiPassword" cargo run --release
```

---

## Address Mapping Quick Reference

In Siemens S7 protocol, LOGO! Variable Memory (`VM`) is addressed as **`DB1`**:

| LOGO! Address | S7 Area      | DB  | Byte   | Bit | Rust Method                                        |
|:------------- |:------------ |:--- |:------ |:--- |:-------------------------------------------------- |
| `V1246.0`     | `S7_AREA_DB` | `1` | `1246` | `0` | `plc.write_bit(S7_AREA_DB, 1, 1246, 0, val).await` |
| `V1246.1`     | `S7_AREA_DB` | `1` | `1246` | `1` | `plc.write_bit(S7_AREA_DB, 1, 1246, 1, val).await` |
| `VB1246`      | `S7_AREA_DB` | `1` | `1246` | —   | `plc.read_db(1, 1246, &mut byte_buf).await`        |
| `VW1118`      | `S7_AREA_DB` | `1` | `1118` | —   | `plc.write_db(1, 1118, &val.to_be_bytes()).await`  |
| `VW1118`      | `S7_AREA_DB` | `1` | `1118` | —   | `plc.read_db(1, 1118, &mut word_buf).await`        |

---

## License & Acknowledgments

- **Rust7 S7 Protocol Implementation:** Originally created by Davide Nardella (Snap7-style native Rust client), adapted to `no_std` and `embedded-io-async`.
