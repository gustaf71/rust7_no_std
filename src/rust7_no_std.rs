// Rust7 - Native Rust S7 client (Snap7‑style) for Siemens PLCs.
// Copyright 2025 - Davide Nardella
// Ported to no_std + async using embedded-io-async

use core::fmt;
use embedded_io_async::{Error as IoError, ErrorKind, Read, ReadExactError, Write};

// Connection types
pub const CT_PG: u16 = 0x0001; // As PG (Default)
pub const CT_OP: u16 = 0x0002; // As OP
pub const CT_S7: u16 = 0x0003; // AS S7 Basic

// Areas
pub const S7_AREA_PE: u8 = 0x81; // Process Inputs
pub const S7_AREA_PA: u8 = 0x82; // Process Outputs
pub const S7_AREA_MK: u8 = 0x83; // Merkers
pub const S7_AREA_DB: u8 = 0x84; // Data Block

// Wordlen
pub const S7_WL_BIT: u8 = 0x01;
pub const S7_WL_BYTE: u8 = 0x02;

// Transport
const TS_RES_BIT: u8 = 0x03;
const TS_RES_BYTE: u8 = 0x04;

// PDU related
const TPKT_ISO_LEN: usize = 7; // ISO Header length
const PDU_LEN_REQ: u16 = 480; // PDU Length requested for negotiation
const ISO_CR_LEN: usize = 22; // Connection request telegram size
const ISO_CONN_REQ: u8 = 0xE0; // ISO connection request
const ISO_CONN_OK: u8 = 0xD0; // ISO connection accepted
const ISO_PN_REQ_LEN: usize = 25; // PDU negotiation request telegram size
const ISO_PN_RES_LEN: usize = 27; // PDU negotiation response telegram size
const ISO_ID: u8 = 0x03; // RFC 1006 ID
const S7_ID: u8 = 0x32; // S7 Protocol ID

const READ_REQ_LEN: usize = 31; // TPKT + ISO + S7 headers
const WRITE_REQ_HDR_LEN: usize = 35; // Write job request header length
const READ_RES_LEN: usize = 18; // Read job response header length
const WRITE_RES_LEN: usize = 15; // Write job response header length

const EOT: u8 = 0x80; // ISO End of Transmission
const RW_RES_OFFSET: usize = 14;

/// Operation successful
const RES_SUCCESS: u8 = 0xFF;
/// Invalid Address requested
const RES_INVALID_ADDRESS: u8 = 0x05;
/// Resource not found
const RES_NOT_FOUND: u8 = 0x0A;

// Macros
macro_rules! hi_part {
    ($x:expr) => {
        (($x >> 8) & 0xFF) as u8
    };
}

macro_rules! lo_part {
    ($x:expr) => {
        ($x & 0xFF) as u8
    };
}

macro_rules! make_u16 {
    ($hi:expr, $lo:expr) => {
        ((($hi as u16) << 8) | ($lo as u16))
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum S7Error {
    Io(ErrorKind),
    NotConnected,
    TcpConnectionFailed,
    ConnectionClosed,
    IsoConnectionFailed,
    IsoFragmentedPacket,
    IsoInvalidHeader,
    IsoInvalidTelegram,
    PduNegotiationFailed,
    InvalidFunParameter,
    S7NotFound,
    S7InvalidAddress,
    S7Unspecified,
    Other(&'static str),
}

impl fmt::Display for S7Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            S7Error::Io(e) => write!(f, "IO error: {:?}", e),
            S7Error::NotConnected => write!(f, "Not connected"),
            S7Error::TcpConnectionFailed => write!(f, "TCP connection failed"),
            S7Error::ConnectionClosed => write!(f, "TCP connection closed by the peer"),
            S7Error::IsoConnectionFailed => write!(f, "ISO-on-TCP connection failed"),
            S7Error::IsoFragmentedPacket => write!(f, "Fragmented ISO Packet"),
            S7Error::IsoInvalidHeader => write!(f, "Invalid ISO Header"),
            S7Error::IsoInvalidTelegram => write!(f, "Invalid ISO Telegram"),
            S7Error::PduNegotiationFailed => write!(f, "S7 PDU negotiation failed"),
            S7Error::InvalidFunParameter => write!(f, "Invalid parameter supplied to the function"),
            S7Error::S7NotFound => write!(f, "S7 Resource not found in the CPU"),
            S7Error::S7InvalidAddress => write!(f, "S7 Invalid address"),
            S7Error::S7Unspecified => write!(f, "S7 unspecified error"),
            S7Error::Other(msg) => write!(f, "{}", msg),
        }
    }
}

fn map_read_exact_err<E: IoError>(err: ReadExactError<E>) -> S7Error {
    match err {
        ReadExactError::UnexpectedEof => S7Error::ConnectionClosed,
        ReadExactError::Other(e) => S7Error::Io(e.kind()),
    }
}

pub struct S7Client<S> {
    stream: Option<S>,
    conn_type: u16,
    max_rd_pdu_data: u16,
    max_wr_pdu_data: u16,
    /// PDU length negotiated by the CPU
    pub pdu_length: u16,
    /// Client connected
    pub connected: bool,
    /// Indicates how many pieces the data to be read or written in the last operation was divided into
    pub chunks: usize,
}

fn check_iso_packet(pdu_length: u16, iso_packet: &[u8; TPKT_ISO_LEN]) -> Result<usize, S7Error> {
    if iso_packet[0] != ISO_ID || iso_packet[4] != 0x02 || iso_packet[5] != 0xF0 {
        return Err(S7Error::IsoInvalidHeader);
    }

    if iso_packet[6] != EOT {
        return Err(S7Error::IsoFragmentedPacket);
    }

    let telegram_length: usize = make_u16!(iso_packet[2], iso_packet[3]) as usize;

    if telegram_length < TPKT_ISO_LEN
        || telegram_length - TPKT_ISO_LEN > pdu_length as usize
        || telegram_length - TPKT_ISO_LEN == 0
    {
        return Err(S7Error::IsoInvalidTelegram);
    }

    Ok(telegram_length - TPKT_ISO_LEN)
}

impl<S> Default for S7Client<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S> S7Client<S> {
    /// Creates a new `S7Client` instance with default settings.
    pub fn new() -> Self {
        S7Client {
            stream: None,
            conn_type: CT_PG,
            max_rd_pdu_data: 0,
            max_wr_pdu_data: 0,
            pdu_length: 0x0000,
            connected: false,
            chunks: 0,
        }
    }

    /// Closes the connection and returns the underlying stream.
    pub fn disconnect(&mut self) -> Option<S> {
        self.connected = false;
        self.stream.take()
    }

    /// Changes the S7 connection type to the PLC (`CT_PG`, `CT_OP`, or `CT_S7`).
    pub fn set_connection_type(&mut self, connection_type: u16) -> Result<(), S7Error> {
        if connection_type < CT_PG || connection_type > CT_S7 {
            return Err(S7Error::InvalidFunParameter);
        }
        self.conn_type = connection_type;
        Ok(())
    }

    fn check_area(&self, area: u8) -> Result<(), S7Error> {
        const AREAS: [u8; 4] = [S7_AREA_PE, S7_AREA_PA, S7_AREA_MK, S7_AREA_DB];
        if !AREAS.contains(&area) {
            return Err(S7Error::InvalidFunParameter);
        }
        Ok(())
    }
}

impl<S: Read + Write> S7Client<S> {
    /// Connects to the S71200 or S71500 families (rack=0, slot=0).
    pub async fn connect_s71200_1500(&mut self, stream: S) -> Result<(), S7Error> {
        self.connect_rack_slot(stream, 0, 0).await
    }

    /// Connects to the S7300 family (rack=0, slot=2).
    pub async fn connect_s7300(&mut self, stream: S) -> Result<(), S7Error> {
        self.connect_rack_slot(stream, 0, 2).await
    }

    /// Connects to a Siemens PLC/Drive using Rack and Slot.
    pub async fn connect_rack_slot(&mut self, stream: S, rack: u16, slot: u16) -> Result<(), S7Error> {
        let local_tsap: u16 = 0x0100;
        let remote_tsap: u16 = (self.conn_type << 8) + (rack * 0x20) + slot;
        self.connect_tsap(stream, local_tsap, remote_tsap).await
    }

    /// Connects to a Siemens ISO-Hardware using TSAP records.
    pub async fn connect_tsap(
        &mut self,
        mut stream: S,
        local_tsap: u16,
        remote_tsap: u16,
    ) -> Result<(), S7Error> {
        self.connected = false;

        // ISO-on-TCP handshake
        let iso_cr: [u8; ISO_CR_LEN] = [
            ISO_ID,
            0x00,
            hi_part!(ISO_CR_LEN),
            lo_part!(ISO_CR_LEN),
            0x11,
            ISO_CONN_REQ,
            0x00,
            0x00,
            0x00,
            0x01,
            0x00,
            0xC0,
            0x01,
            0x0A,
            0xC1,
            0x02,
            hi_part!(local_tsap),
            lo_part!(local_tsap),
            0xC2,
            0x02,
            hi_part!(remote_tsap),
            lo_part!(remote_tsap),
        ];

        stream
            .write_all(&iso_cr)
            .await
            .map_err(|e| S7Error::Io(e.kind()))?;
        stream.flush().await.map_err(|e| S7Error::Io(e.kind()))?;

        let mut iso_resp = [0u8; ISO_CR_LEN];
        stream
            .read_exact(&mut iso_resp)
            .await
            .map_err(|_| S7Error::IsoConnectionFailed)?;

        if iso_resp[5] != ISO_CONN_OK {
            return Err(S7Error::IsoConnectionFailed);
        }

        // S7 PDU Negotiation Telegram
        let s7_pn: [u8; ISO_PN_REQ_LEN] = [
            ISO_ID,
            0x00,
            0x00,
            0x19,
            0x02,
            0xf0,
            0x80,
            S7_ID,
            0x01,
            0x00,
            0x00,
            0x04,
            0x00,
            0x00,
            0x08,
            0x00,
            0x00,
            0xf0,
            0x00,
            0x00,
            0x01,
            0x00,
            0x01,
            hi_part!(PDU_LEN_REQ),
            lo_part!(PDU_LEN_REQ),
        ];

        stream
            .write_all(&s7_pn)
            .await
            .map_err(|e| S7Error::Io(e.kind()))?;
        stream.flush().await.map_err(|e| S7Error::Io(e.kind()))?;

        let mut pn_resp = [0u8; ISO_PN_RES_LEN];
        stream
            .read_exact(&mut pn_resp)
            .await
            .map_err(|_| S7Error::PduNegotiationFailed)?;

        if pn_resp[0] != ISO_ID || pn_resp[7] != S7_ID || pn_resp[17] != 0x00 {
            return Err(S7Error::PduNegotiationFailed);
        }

        self.pdu_length = make_u16!(pn_resp[25], pn_resp[26]);
        if self.pdu_length == 0 {
            return Err(S7Error::PduNegotiationFailed);
        }

        self.max_rd_pdu_data = self.pdu_length - 18;
        self.max_wr_pdu_data = self.pdu_length - 28;

        self.stream = Some(stream);
        self.connected = true;

        Ok(())
    }

    /// Reads a block of data from a specific S7 memory area.
    pub async fn read_area(
        &mut self,
        area: u8,
        db_number: u16,
        start: u16,
        wordlen: u8,
        buffer: &mut [u8],
    ) -> Result<(), S7Error> {
        self.chunks = 0;
        self.check_area(area)?;

        if wordlen != S7_WL_BIT && wordlen != S7_WL_BYTE {
            return Err(S7Error::InvalidFunParameter);
        }

        if !self.connected {
            return Err(S7Error::NotConnected);
        }

        let datasize: u16 = if wordlen == S7_WL_BYTE {
            buffer.len().min(u16::MAX as usize) as u16
        } else {
            1
        };

        let stream = self.stream.as_mut().ok_or(S7Error::NotConnected)?;

        let mut offset = 0;
        let mut long_start: u32 = start as u32;

        while offset < datasize {
            let remaining = datasize - offset;
            let chunk_size = remaining.min(self.max_rd_pdu_data);
            self.chunks += 1;

            let mut request: [u8; READ_REQ_LEN] = [
                ISO_ID,
                0x00,
                0x00,
                0x1f,
                0x02,
                0xf0,
                0x80,
                S7_ID,
                0x01,
                0x00,
                0x00,
                0x05,
                0x00,
                0x00,
                0x0e,
                0x00,
                0x00,
                0x04,
                0x01,
                0x12,
                0x0a,
                0x10,
                wordlen,
                hi_part!(chunk_size),
                lo_part!(chunk_size),
                hi_part!(db_number),
                lo_part!(db_number),
                area,
                0x00,
                0x00,
                0x00,
            ];

            let address = if wordlen == S7_WL_BIT {
                long_start
            } else {
                long_start << 3
            };

            request[28] = ((address >> 16) & 0xFF) as u8;
            request[29] = ((address >> 8) & 0xFF) as u8;
            request[30] = (address & 0xFF) as u8;

            stream
                .write_all(&request)
                .await
                .map_err(|e| S7Error::Io(e.kind()))?;
            stream.flush().await.map_err(|e| S7Error::Io(e.kind()))?;

            let mut iso_packet = [0u8; TPKT_ISO_LEN];
            stream
                .read_exact(&mut iso_packet)
                .await
                .map_err(map_read_exact_err)?;

            let s7_comm_size = check_iso_packet(self.pdu_length, &iso_packet)?;

            if s7_comm_size < READ_RES_LEN || s7_comm_size > PDU_LEN_REQ as usize {
                return Err(S7Error::IsoInvalidTelegram);
            }

            let mut response = [0u8; PDU_LEN_REQ as usize];
            stream
                .read_exact(&mut response[..s7_comm_size])
                .await
                .map_err(map_read_exact_err)?;

            if response[RW_RES_OFFSET] != RES_SUCCESS {
                match response[RW_RES_OFFSET] {
                    RES_NOT_FOUND => return Err(S7Error::S7NotFound),
                    RES_INVALID_ADDRESS => return Err(S7Error::S7InvalidAddress),
                    _ => return Err(S7Error::S7Unspecified),
                }
            }

            let available = s7_comm_size - READ_RES_LEN;
            let copy_len = available.min(chunk_size as usize);
            let payload = &response[READ_RES_LEN..READ_RES_LEN + copy_len];
            buffer[offset as usize..offset as usize + copy_len].copy_from_slice(payload);

            offset += chunk_size;
            long_start += chunk_size as u32;
        }

        Ok(())
    }

    /// Writes a block of data to a specific S7 memory area.
    pub async fn write_area(
        &mut self,
        area: u8,
        db_number: u16,
        start: u16,
        wordlen: u8,
        buffer: &[u8],
    ) -> Result<(), S7Error> {
        self.chunks = 0;
        self.check_area(area)?;

        if wordlen != S7_WL_BIT && wordlen != S7_WL_BYTE {
            return Err(S7Error::InvalidFunParameter);
        }

        if !self.connected {
            return Err(S7Error::NotConnected);
        }

        let stream = self.stream.as_mut().ok_or(S7Error::NotConnected)?;
        let mut offset = 0;
        let mut long_start: u32 = start as u32;

        let datasize: usize = if wordlen == S7_WL_BYTE {
            buffer.len().min(u16::MAX as usize)
        } else {
            1
        };

        let transport: u8 = if wordlen == S7_WL_BIT {
            TS_RES_BIT
        } else {
            TS_RES_BYTE
        };

        let mut request_buf = [0u8; PDU_LEN_REQ as usize + TPKT_ISO_LEN];

        while offset < datasize {
            self.chunks += 1;
            let chunk_size = (datasize - offset).min(self.max_wr_pdu_data as usize);
            let chunk = &buffer[offset..offset + chunk_size];

            let bits_payload: u16 = if wordlen == S7_WL_BIT {
                1
            } else {
                (chunk_size << 3) as u16
            };

            let total_len = WRITE_REQ_HDR_LEN + chunk_size;

            request_buf[0] = ISO_ID;
            request_buf[1] = 0x00;
            request_buf[2] = hi_part!(total_len);
            request_buf[3] = lo_part!(total_len);
            request_buf[4] = 0x02;
            request_buf[5] = 0xf0;
            request_buf[6] = 0x80;
            request_buf[7] = S7_ID;
            request_buf[8] = 0x01;
            request_buf[9] = 0x00;
            request_buf[10] = 0x00;
            request_buf[11] = 0x05;
            request_buf[12] = 0x00;
            request_buf[13] = 0x00;
            request_buf[14] = 0x0e;
            request_buf[15] = hi_part!(chunk_size + 4);
            request_buf[16] = lo_part!(chunk_size + 4);
            request_buf[17] = 0x05;
            request_buf[18] = 0x01;
            request_buf[19] = 0x12;
            request_buf[20] = 0x0a;
            request_buf[21] = 0x10;
            request_buf[22] = wordlen;
            request_buf[23] = hi_part!(chunk_size);
            request_buf[24] = lo_part!(chunk_size);
            request_buf[25] = hi_part!(db_number);
            request_buf[26] = lo_part!(db_number);
            request_buf[27] = area;

            let address = if wordlen == S7_WL_BIT {
                long_start
            } else {
                long_start << 3
            };

            request_buf[28] = ((address >> 16) & 0xFF) as u8;
            request_buf[29] = ((address >> 8) & 0xFF) as u8;
            request_buf[30] = (address & 0xFF) as u8;
            request_buf[31] = 0x00;
            request_buf[32] = transport;
            request_buf[33] = hi_part!(bits_payload);
            request_buf[34] = lo_part!(bits_payload);

            request_buf[WRITE_REQ_HDR_LEN..total_len].copy_from_slice(chunk);

            stream
                .write_all(&request_buf[..total_len])
                .await
                .map_err(|e| S7Error::Io(e.kind()))?;
            stream.flush().await.map_err(|e| S7Error::Io(e.kind()))?;

            let mut iso_packet = [0u8; TPKT_ISO_LEN];
            stream
                .read_exact(&mut iso_packet)
                .await
                .map_err(map_read_exact_err)?;

            let s7_comm_size = check_iso_packet(self.pdu_length, &iso_packet)?;

            if s7_comm_size < WRITE_RES_LEN || s7_comm_size > PDU_LEN_REQ as usize {
                return Err(S7Error::IsoInvalidTelegram);
            }

            let mut response = [0u8; PDU_LEN_REQ as usize];
            stream
                .read_exact(&mut response[..s7_comm_size])
                .await
                .map_err(map_read_exact_err)?;

            if response[RW_RES_OFFSET] != RES_SUCCESS {
                match response[RW_RES_OFFSET] {
                    RES_NOT_FOUND => return Err(S7Error::S7NotFound),
                    RES_INVALID_ADDRESS => return Err(S7Error::S7InvalidAddress),
                    _ => return Err(S7Error::S7Unspecified),
                }
            }

            offset += chunk_size;
            long_start += chunk_size as u32;
        }

        Ok(())
    }

    /// Reads a block of bytes from a specific Data Block (DB).
    pub async fn read_db(&mut self, db_number: u16, start: u16, buffer: &mut [u8]) -> Result<(), S7Error> {
        self.read_area(S7_AREA_DB, db_number, start, S7_WL_BYTE, buffer).await
    }

    /// Reads a bit from a specific S7 memory area.
    pub async fn read_bit(
        &mut self,
        area: u8,
        db_number: u16,
        byte_num: u16,
        bit_idx: u8,
    ) -> Result<bool, S7Error> {
        if bit_idx > 7 {
            return Err(S7Error::InvalidFunParameter);
        }
        let start: u16 = byte_num * 8 + bit_idx as u16;
        let mut buffer = [0u8; 1];
        self.read_area(area, db_number, start, S7_WL_BIT, &mut buffer).await?;
        Ok(buffer[0] != 0)
    }

    /// Writes a block of bytes to a specific Data Block (DB).
    pub async fn write_db(&mut self, db_number: u16, start: u16, buffer: &[u8]) -> Result<(), S7Error> {
        self.write_area(S7_AREA_DB, db_number, start, S7_WL_BYTE, buffer).await
    }

    /// Writes a bit to a specific S7 memory area.
    pub async fn write_bit(
        &mut self,
        area: u8,
        db_number: u16,
        byte_num: u16,
        bit_idx: u8,
        value: bool,
    ) -> Result<(), S7Error> {
        if bit_idx > 7 {
            return Err(S7Error::InvalidFunParameter);
        }
        let start: u16 = byte_num * 8 + bit_idx as u16;
        let data = [value as u8; 1];
        self.write_area(area, db_number, start, S7_WL_BIT, &data).await
    }
}

impl<S> Drop for S7Client<S> {
    fn drop(&mut self) {
        self.disconnect();
    }
}
