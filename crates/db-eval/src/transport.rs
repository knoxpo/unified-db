//! Bounded benchmark-only clients. Unsupported protocol features fail explicitly.
use crate::{Failure, Result, stats::Outcome};
use base64::Engine as _;
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
const MAX: usize = 32 * 1024 * 1024;
const HEADER: usize = 64 * 1024;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Endpoint {
    pub address: String,
    pub server_name: String,
    pub ca_cert: PathBuf,
    pub client_cert: Option<PathBuf>,
    pub client_key: Option<PathBuf>,
    pub credential_file: Option<PathBuf>,
    pub username: String,
    pub database: String,
    pub plaintext: bool,
}
pub enum Socket {
    Tls(Box<StreamOwned<ClientConnection, TcpStream>>),
    Plain(TcpStream),
}
impl Read for Socket {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Tls(s) => s.read(bytes),
            Self::Plain(s) => s.read(bytes),
        }
    }
}
impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Self::Tls(s) => s.write(bytes),
            Self::Plain(s) => s.write(bytes),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Self::Tls(s) => s.flush(),
            Self::Plain(s) => s.flush(),
        }
    }
}
impl Endpoint {
    pub fn credential(&self) -> Result<String> {
        let bytes = fs::read(
            self.credential_file
                .as_ref()
                .ok_or_else(|| Failure::error("credential file required"))?,
        )?;
        let secret = String::from_utf8(bytes)
            .map_err(|_| Failure::error("credential encoding"))?
            .trim()
            .to_owned();
        if secret.is_empty() || secret.bytes().any(|b| b < 32 || b == 127) {
            return Err(Failure::error("invalid credential"));
        }
        Ok(secret)
    }
    pub fn connect(&self, postgres: bool) -> Result<Socket> {
        let addresses: Vec<_> = self.address.to_socket_addrs()?.collect();
        let address = addresses
            .first()
            .ok_or_else(|| Failure::error("unresolved address"))?;
        if self.plaintext && !address.ip().is_loopback() {
            return Err(Failure::error("plaintext overhead track requires loopback"));
        }
        let mut socket = TcpStream::connect_timeout(address, Duration::from_secs(10))?;
        socket.set_nodelay(true)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        socket.set_write_timeout(Some(Duration::from_secs(5)))?;
        if self.plaintext {
            return Ok(Socket::Plain(socket));
        }
        if postgres {
            socket.write_all(&[0, 0, 0, 8, 4, 210, 22, 47])?;
            let mut reply = [0];
            socket.read_exact(&mut reply)?;
            if reply[0] != b'S' {
                return Err(Failure::error("PostgreSQL refused TLS"));
            }
        }
        let mut roots = RootCertStore::empty();
        for cert in
            CertificateDer::pem_file_iter(&self.ca_cert).map_err(|_| Failure::error("CA PEM"))?
        {
            roots
                .add(cert.map_err(|_| Failure::error("CA certificate"))?)
                .map_err(|_| Failure::error("CA trust"))?;
        }
        let builder =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| Failure::error("TLS protocol versions"))?
                .with_root_certificates(roots);
        let config = match (&self.client_cert, &self.client_key) {
            (None, None) => builder.with_no_client_auth(),
            (Some(cert), Some(key)) => {
                let certs = CertificateDer::pem_file_iter(cert)
                    .map_err(|_| Failure::error("client PEM"))?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(|_| Failure::error("client certificate"))?;
                let key =
                    PrivateKeyDer::from_pem_file(key).map_err(|_| Failure::error("client key"))?;
                builder
                    .with_client_auth_cert(certs, key)
                    .map_err(|_| Failure::error("client authentication configuration"))?
            }
            _ => return Err(Failure::error("client certificate and key must be paired")),
        };
        let name = ServerName::try_from(self.server_name.clone())
            .map_err(|_| Failure::error("TLS server name"))?;
        let mut tls = StreamOwned::new(
            ClientConnection::new(Arc::new(config), name)
                .map_err(|_| Failure::error("TLS configuration"))?,
            socket,
        );
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock)?;
        }
        Ok(Socket::Tls(Box::new(tls)))
    }
}
fn line(reader: &mut impl BufRead) -> Result<String> {
    let mut bytes = Vec::new();
    let read = reader
        .take((HEADER + 1) as u64)
        .read_until(b'\n', &mut bytes)?;
    if read == 0 || read > HEADER || !bytes.ends_with(b"\r\n") {
        return Err(Failure::error("invalid or oversized protocol line"));
    }
    String::from_utf8(bytes).map_err(|_| Failure::error("protocol line encoding"))
}

pub struct Http {
    stream: BufReader<Socket>,
    host: String,
    authorization: String,
}
impl Http {
    pub fn connect(endpoint: &Endpoint) -> Result<Self> {
        let secret = endpoint.credential()?;
        let authorization = if endpoint.username == "elastic" {
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(format!("elastic:{secret}"))
            )
        } else if endpoint.username.is_empty() {
            format!("Bearer {secret}")
        } else {
            format!("ApiKey {secret}")
        };
        if endpoint.address.bytes().any(|b| b <= 32 || b == 127) {
            return Err(Failure::error("invalid HTTP host"));
        }
        Ok(Self {
            stream: BufReader::new(endpoint.connect(false)?),
            host: endpoint.address.clone(),
            authorization,
        })
    }
    pub fn json(&mut self, method: &str, path: &str, body: &Value) -> Result<Value> {
        self.call(
            method,
            path,
            "application/json",
            &serde_json::to_vec(body).map_err(|_| Failure::error("JSON encoding"))?,
        )
    }
    pub fn call(&mut self, method: &str, path: &str, kind: &str, body: &[u8]) -> Result<Value> {
        if body.len() > MAX
            || ![method, path, kind]
                .iter()
                .all(|s| !s.contains(['\r', '\n']))
        {
            return Err(Failure::error("invalid HTTP request"));
        }
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\r\n",
            self.host,
            self.authorization,
            body.len()
        );
        let mut frame = head.into_bytes();
        frame.extend_from_slice(body);
        let socket = self.stream.get_mut();
        socket.write_all(&frame)?;
        socket.flush()?;
        let status = line(&mut self.stream)?;
        let status: u16 = status
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| Failure::error("HTTP status"))?
            .parse()
            .map_err(|_| Failure::error("HTTP status"))?;
        let (mut length, mut chunked, mut size) = (None, false, 0);
        loop {
            let header = line(&mut self.stream)?;
            size += header.len();
            if size > HEADER {
                return Err(Failure::error("oversized HTTP headers"));
            }
            if header == "\r\n" {
                break;
            }
            let header = header.to_ascii_lowercase();
            if let Some(v) = header.strip_prefix("content-length:") {
                if length.is_some() {
                    return Err(Failure::error("duplicate content length"));
                }
                length = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|_| Failure::error("HTTP length"))?,
                );
            }
            if let Some(v) = header.strip_prefix("transfer-encoding:") {
                if v.trim() != "chunked" {
                    return Err(Failure::error("unsupported transfer encoding"));
                }
                chunked = true;
            }
        }
        if chunked && length.is_some() {
            return Err(Failure::error("ambiguous HTTP framing"));
        }
        let mut payload = Vec::new();
        if chunked {
            loop {
                let chunk = line(&mut self.stream)?;
                let size = usize::from_str_radix(chunk.trim().split(';').next().unwrap_or(""), 16)
                    .map_err(|_| Failure::error("HTTP chunk size"))?;
                if size == 0 {
                    if line(&mut self.stream)? != "\r\n" {
                        return Err(Failure::error("unsupported HTTP trailers"));
                    }
                    break;
                }
                if size > MAX.saturating_sub(payload.len()) {
                    return Err(Failure::error("oversized HTTP response"));
                }
                let start = payload.len();
                payload.resize(start + size, 0);
                self.stream.read_exact(&mut payload[start..])?;
                let mut crlf = [0; 2];
                self.stream.read_exact(&mut crlf)?;
                if crlf != *b"\r\n" {
                    return Err(Failure::error("HTTP chunk terminator"));
                }
            }
        } else {
            let length = length.ok_or_else(|| Failure::error("HTTP response must be framed"))?;
            if length > MAX {
                return Err(Failure::error("oversized HTTP response"));
            }
            payload.resize(length, 0);
            self.stream.read_exact(&mut payload)?;
        }
        if !(200..300).contains(&status) {
            return Err(Failure {
                outcome: Outcome::Error,
                message: format!("HTTP status {status}; response body redacted"),
            });
        }
        if payload.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&payload).map_err(|_| Failure::error("HTTP JSON response"))
        }
    }
}

pub struct Postgres {
    stream: Socket,
}
impl Postgres {
    pub fn connect(endpoint: &Endpoint) -> Result<Self> {
        for value in [&endpoint.username, &endpoint.database] {
            if value.contains('\0') {
                return Err(Failure::error("invalid PostgreSQL startup value"));
            }
        }
        let mut stream = endpoint.connect(true)?;
        let mut startup = vec![0, 3, 0, 0];
        startup.extend_from_slice(
            format!(
                "user\0{}\0database\0{}\0application_name\0unified-db-eval\0\0",
                endpoint.username, endpoint.database
            )
            .as_bytes(),
        );
        let mut frame = ((startup.len() + 4) as u32).to_be_bytes().to_vec();
        frame.extend_from_slice(&startup);
        stream.write_all(&frame)?;
        stream.flush()?;
        let mut client = Self { stream };
        client.receive(true)?;
        client.query(
            "SET default_transaction_isolation = 'serializable'; SET statement_timeout = '5s'",
        )?;
        Ok(client)
    }
    pub fn query(&mut self, query: &str) -> Result<Vec<Vec<String>>> {
        if query.len() >= MAX || query.contains('\0') {
            return Err(Failure::error("invalid PostgreSQL query"));
        }
        let mut frame = vec![b'Q'];
        frame.extend_from_slice(&((query.len() + 5) as u32).to_be_bytes());
        frame.extend_from_slice(query.as_bytes());
        frame.push(0);
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        self.receive(false)
    }
    fn receive(&mut self, startup: bool) -> Result<Vec<Vec<String>>> {
        let mut rows = Vec::new();
        let mut total = 0usize;
        let mut error = None;
        loop {
            let mut header = [0; 5];
            self.stream.read_exact(&mut header)?;
            let length = u32::from_be_bytes(header[1..].try_into().unwrap()) as usize;
            if !(4..=MAX).contains(&length) || total > MAX - length {
                return Err(Failure::error("oversized PostgreSQL response"));
            }
            total += length;
            let mut body = vec![0; length - 4];
            self.stream.read_exact(&mut body)?;
            match header[0] {
                b'R' if startup => {
                    if body != [0, 0, 0, 0] {
                        return Err(Failure::error(
                            "benchmark PostgreSQL adapter requires certificate authentication",
                        ));
                    }
                }
                b'E' => {
                    let conflict = body.windows(6).any(|s| s == b"40001\0");
                    let denied = body.windows(6).any(|s| s == b"42501\0");
                    error = Some(Failure {
                        outcome: if conflict {
                            Outcome::Conflict
                        } else {
                            Outcome::Error
                        },
                        message: if denied {
                            "PostgreSQL permission denied"
                        } else {
                            "PostgreSQL error; detail redacted"
                        }
                        .into(),
                    });
                }
                b'D' => rows.push(decode_row(&body)?),
                b'Z' => return error.map_or(Ok(rows), Err),
                b'T' | b'C' | b'S' | b'K' | b'N' | b'I' => (),
                _ => return Err(Failure::error("unsupported PostgreSQL response")),
            }
        }
    }
}
fn decode_row(body: &[u8]) -> Result<Vec<String>> {
    if body.len() < 2 {
        return Err(Failure::error("short PostgreSQL row"));
    }
    let count = u16::from_be_bytes(body[..2].try_into().unwrap());
    let mut at = 2;
    let mut fields = Vec::new();
    for _ in 0..count {
        let len = body
            .get(at..at + 4)
            .ok_or_else(|| Failure::error("short PostgreSQL field"))?;
        let len = i32::from_be_bytes(len.try_into().unwrap());
        at += 4;
        if len < 0 {
            return Err(Failure::error("unexpected null benchmark field"));
        }
        let bytes = body
            .get(at..at + len as usize)
            .ok_or_else(|| Failure::error("short PostgreSQL value"))?;
        fields.push(
            String::from_utf8(bytes.to_vec())
                .map_err(|_| Failure::error("PostgreSQL value encoding"))?,
        );
        at += len as usize;
    }
    if at != body.len() {
        return Err(Failure::error("trailing PostgreSQL row bytes"));
    }
    Ok(fields)
}

pub struct Redis {
    stream: BufReader<Socket>,
}
impl Redis {
    pub fn connect(endpoint: &Endpoint) -> Result<Self> {
        let mut client = Self {
            stream: BufReader::new(endpoint.connect(false)?),
        };
        if client.command(&["AUTH", &endpoint.username, &endpoint.credential()?])?
            != Some("OK".into())
        {
            return Err(Failure::error("Redis authentication response"));
        }
        Ok(client)
    }
    pub fn command(&mut self, args: &[&str]) -> Result<Option<String>> {
        let frame = redis_frame(args)?;
        let socket = self.stream.get_mut();
        socket.write_all(&frame)?;
        socket.flush()?;
        let response = line(&mut self.stream)?;
        match response.as_bytes()[0] {
            b'+' | b':' => Ok(Some(response[1..response.len() - 2].to_owned())),
            b'-' => Err(Failure::error(if response.starts_with("-NOPERM ") {
                "Redis permission denied"
            } else {
                "Redis error; detail redacted"
            })),
            b'$' => {
                let length: i64 = response[1..]
                    .trim()
                    .parse()
                    .map_err(|_| Failure::error("Redis bulk length"))?;
                if length == -1 {
                    return Ok(None);
                }
                if !(0..=MAX as i64).contains(&length) {
                    return Err(Failure::error("oversized Redis response"));
                }
                let mut bytes = vec![0; length as usize + 2];
                self.stream.read_exact(&mut bytes)?;
                if !bytes.ends_with(b"\r\n") {
                    return Err(Failure::error("Redis bulk terminator"));
                }
                bytes.truncate(length as usize);
                Ok(Some(
                    String::from_utf8(bytes).map_err(|_| Failure::error("Redis bulk encoding"))?,
                ))
            }
            _ => Err(Failure::error("unsupported RESP response")),
        }
    }
}
fn redis_frame(args: &[&str]) -> Result<Vec<u8>> {
    let bytes = args
        .iter()
        .try_fold(32usize, |n, arg| n.checked_add(arg.len())?.checked_add(32))
        .ok_or_else(|| Failure::error("RESP request size overflow"))?;
    if bytes > MAX {
        return Err(Failure::error("oversized RESP request"));
    }
    let mut frame = Vec::with_capacity(bytes);
    write!(&mut frame, "*{}\r\n", args.len())?;
    for arg in args {
        write!(&mut frame, "${}\r\n{arg}\r\n", arg.len())?;
    }
    Ok(frame)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resp_frames_count_utf8_bytes_and_preserve_embedded_delimiters() {
        assert_eq!(
            redis_frame(&["SET", "k", "é\r\n"]).unwrap(),
            b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$4\r\n\xc3\xa9\r\n\r\n"
        );
        assert!(redis_frame(&[&"x".repeat(MAX)]).is_err());
    }
    #[test]
    fn protocol_lengths_and_eof_fail_closed() {
        assert!(line(&mut &b"HTTP/1.1 200 OK"[..]).is_err());
        assert!(line(&mut &b""[..]).is_err());
        assert!(line(&mut &vec![b'x'; HEADER + 1][..]).is_err());
        assert!(decode_row(&[0, 1, 0, 0, 0, 8, b'a']).is_err());
        assert!(decode_row(&[0, 0, 9]).is_err());
        assert_eq!(decode_row(&[0, 1, 0, 0, 0, 1, b'x']).unwrap(), vec!["x"]);
    }
}
