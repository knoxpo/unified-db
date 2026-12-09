//! A small blocking Redis client: RESP2 over TCP or TLS, one command at a time, with
//! bounded replies. It serves `udb stats` and the Studio; applications use generated clients.
use crate::Result;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};

/// The most reply bytes one command may bring back.
const MAX_REPLY: usize = 16 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const TIMEOUT: Duration = Duration::from_secs(10);

/// One reply. A bulk string is text here: bytes that are not UTF-8 are shown lossily.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Nil,
    Int(i64),
    Text(String),
    Array(Vec<Reply>),
}
impl Reply {
    pub fn text(&self) -> Option<&str> {
        match self {
            Reply::Text(text) => Some(text),
            _ => None,
        }
    }
    pub fn items(&self) -> &[Reply] {
        match self {
            Reply::Array(items) => items,
            _ => &[],
        }
    }
}

/// Where a `redis://` or `rediss://` URL points.
#[derive(Debug, PartialEq)]
struct Target {
    tls: bool,
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
    database: Option<u32>,
}

fn percent_decode(text: &str) -> Result<String> {
    let (bytes, mut out, mut i) = (text.as_bytes(), Vec::new(), 0);
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text
                .get(i + 1..i + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                .ok_or("the Redis URL has a broken % escape")?;
            out.push(hex);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "the Redis URL is not UTF-8".into())
}

/// `redis[s]://[user[:password]@]host[:port][/database]`. A query string is refused rather
/// than ignored.
fn target(url: &str) -> Result<Target> {
    let (tls, rest) = match (url.strip_prefix("redis://"), url.strip_prefix("rediss://")) {
        (Some(rest), _) => (false, rest),
        (_, Some(rest)) => (true, rest),
        _ => return Err("a Redis URL starts with redis:// or rediss://".into()),
    };
    if rest.contains(['?', '#']) {
        return Err("a Redis URL takes no query string or fragment".into());
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    let (user_info, address) = match authority.rsplit_once('@') {
        Some((user_info, address)) => (Some(user_info), address),
        None => (None, authority),
    };
    let (username, password) = match user_info.map(|info| info.split_once(':').ok_or(info)) {
        None => (None, None),
        // `redis://secret@host` is a password alone, as redis-cli reads it.
        Some(Err(secret)) => (None, Some(percent_decode(secret)?)),
        Some(Ok((user, password))) => (
            Some(percent_decode(user)?).filter(|user| !user.is_empty()),
            Some(percent_decode(password)?),
        ),
    };
    // An IPv6 address is written in brackets.
    let (host, port) = match address.strip_prefix('[').and_then(|a| a.split_once(']')) {
        Some((host, port)) => (host, port.strip_prefix(':')),
        None => match address.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (address, None),
        },
    };
    if host.is_empty() {
        return Err("the Redis URL names no host".into());
    }
    let port = match port {
        Some(port) => port
            .parse()
            .map_err(|_| "the Redis URL's port is not a number")?,
        None => 6379,
    };
    let database = match path {
        "" => None,
        number => Some(
            number
                .parse()
                .map_err(|_| "the Redis URL's database is not a number")?,
        ),
    };
    Ok(Target {
        tls,
        host: host.into(),
        port,
        username,
        password,
        database,
    })
}

enum Socket {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}
impl Read for Socket {
    fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Socket::Plain(s) => s.read(bytes),
            Socket::Tls(s) => s.read(bytes),
        }
    }
}
impl Write for Socket {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self {
            Socket::Plain(s) => s.write(bytes),
            Socket::Tls(s) => s.write(bytes),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Socket::Plain(s) => s.flush(),
            Socket::Tls(s) => s.flush(),
        }
    }
}

pub struct Redis {
    stream: BufReader<Socket>,
}

fn io<T>(result: std::io::Result<T>) -> Result<T> {
    result.map_err(|e| format!("Redis: {e}"))
}

impl Redis {
    /// Connects, authenticates when the URL carries a password, and selects its database.
    /// `rediss://` is TLS verified against the system's root certificates.
    pub fn connect(url: &str) -> Result<Self> {
        let target = target(url)?;
        let address = io((target.host.as_str(), target.port).to_socket_addrs())?
            .next()
            .ok_or_else(|| format!("Redis: {} has no address", target.host))?;
        let tcp = io(TcpStream::connect_timeout(&address, TIMEOUT))?;
        io(tcp.set_read_timeout(Some(TIMEOUT)))?;
        io(tcp.set_write_timeout(Some(TIMEOUT)))?;
        let socket = if target.tls {
            let name = rustls::pki_types::ServerName::try_from(target.host.clone())
                .map_err(|_| format!("Redis: `{}` is not a TLS server name", target.host))?;
            let session = rustls::ClientConnection::new(Arc::new(crate::introspect::tls()?), name)
                .map_err(|e| format!("Redis: {e}"))?;
            Socket::Tls(Box::new(rustls::StreamOwned::new(session, tcp)))
        } else {
            Socket::Plain(tcp)
        };
        let mut redis = Redis {
            stream: BufReader::new(socket),
        };
        if let Some(password) = &target.password {
            match &target.username {
                Some(user) => redis.command(&["AUTH", user, password])?,
                None => redis.command(&["AUTH", password])?,
            };
        }
        if let Some(database) = target.database {
            redis.command(&["SELECT", &database.to_string()])?;
        }
        Ok(redis)
    }

    /// Sends one command and reads its reply. An error reply is an `Err` with the server's text.
    pub fn command(&mut self, args: &[&str]) -> Result<Reply> {
        let mut frame = format!("*{}\r\n", args.len()).into_bytes();
        for arg in args {
            frame.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
            frame.extend_from_slice(arg.as_bytes());
            frame.extend_from_slice(b"\r\n");
        }
        let socket = self.stream.get_mut();
        io(socket.write_all(&frame))?;
        io(socket.flush())?;
        let mut budget = MAX_REPLY;
        read_reply(&mut self.stream, &mut budget, 0)
    }
}

fn spend(budget: &mut usize, bytes: usize) -> Result<()> {
    *budget = budget
        .checked_sub(bytes)
        .ok_or("Redis: the reply is larger than 16 MiB")?;
    Ok(())
}

fn read_reply(stream: &mut impl BufRead, budget: &mut usize, depth: usize) -> Result<Reply> {
    if depth > MAX_DEPTH {
        return Err("Redis: the reply nests too deeply".into());
    }
    let mut line = Vec::new();
    io(stream.take(*budget as u64 + 1).read_until(b'\n', &mut line))?;
    spend(budget, line.len())?;
    let Some(body) = line.strip_suffix(b"\r\n").filter(|body| !body.is_empty()) else {
        return Err("Redis: the connection closed or sent a broken reply".into());
    };
    let text = String::from_utf8_lossy(&body[1..]).into_owned();
    let length = |text: &str| -> Result<Option<usize>> {
        match text.parse::<i64>() {
            Ok(-1) => Ok(None),
            Ok(n) if n >= 0 => Ok(Some(n as usize)),
            _ => Err("Redis: a reply length is not a number".into()),
        }
    };
    match body[0] {
        b'+' => Ok(Reply::Text(text)),
        // The server words its own errors; they are printed, so control characters are escaped.
        b'-' => Err(format!("Redis: {}", crate::printable(&text))),
        b':' => text
            .parse()
            .map(Reply::Int)
            .map_err(|_| "Redis: an integer reply is not a number".into()),
        b'$' => {
            let Some(length) = length(&text)? else {
                return Ok(Reply::Nil);
            };
            spend(budget, length + 2)?;
            let mut bytes = vec![0; length + 2];
            io(stream.read_exact(&mut bytes))?;
            if !bytes.ends_with(b"\r\n") {
                return Err("Redis: a bulk reply has no terminator".into());
            }
            bytes.truncate(length);
            Ok(Reply::Text(String::from_utf8_lossy(&bytes).into_owned()))
        }
        b'*' => {
            let Some(length) = length(&text)? else {
                return Ok(Reply::Nil);
            };
            // Each element costs at least three bytes, which bounds the count; nothing is
            // allocated for elements that have not arrived.
            if length.saturating_mul(3) > *budget {
                return Err("Redis: the reply is larger than 16 MiB".into());
            }
            let mut items = Vec::new();
            for _ in 0..length {
                items.push(read_reply(stream, budget, depth + 1)?);
            }
            Ok(Reply::Array(items))
        }
        other => Err(format!("Redis: unsupported reply type `{}`", other as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(bytes: &[u8]) -> Result<Reply> {
        read_reply(&mut &bytes[..], &mut MAX_REPLY.clone(), 0)
    }

    #[test]
    fn replies_of_every_kind_are_read_and_broken_ones_refused() {
        assert_eq!(reply(b"+OK\r\n"), Ok(Reply::Text("OK".into())));
        assert_eq!(reply(b":-7\r\n"), Ok(Reply::Int(-7)));
        assert_eq!(reply(b"$-1\r\n"), Ok(Reply::Nil));
        assert_eq!(
            reply(b"$5\r\na\r\nb!\r\n"),
            Ok(Reply::Text("a\r\nb!".into()))
        );
        assert_eq!(
            reply(b"*2\r\n$1\r\n0\r\n*2\r\n$1\r\na\r\n:3\r\n"),
            Ok(Reply::Array(vec![
                Reply::Text("0".into()),
                Reply::Array(vec![Reply::Text("a".into()), Reply::Int(3)]),
            ]))
        );
        assert_eq!(reply(b"-ERR no\r\n"), Err("Redis: ERR no".into()));
        assert_eq!(
            reply(b"-ERR \x1b[2J\r\n"),
            Err("Redis: ERR \\u{1b}[2J".into())
        );
        for broken in [
            &b""[..],
            b"+OK",
            b"$5\r\nab\r\n",
            b"$3\r\nabcXY",
            b"*x\r\n",
            b"%1\r\n",
        ] {
            assert!(reply(broken).is_err(), "{broken:?}");
        }
        // A length the reply cannot honour is refused before anything is allocated for it.
        assert!(reply(b"$99999999999\r\n").unwrap_err().contains("16 MiB"));
        assert!(reply(b"*99999999999\r\n").unwrap_err().contains("16 MiB"));
        let deep = b"*1\r\n".repeat(MAX_DEPTH + 2);
        assert!(reply(&deep).unwrap_err().contains("nests"));
    }

    #[test]
    fn a_url_names_host_port_credentials_and_database() {
        let plain = target("redis://localhost").unwrap();
        assert_eq!(
            (plain.tls, plain.host.as_str(), plain.port),
            (false, "localhost", 6379)
        );
        assert_eq!(
            (plain.username, plain.password, plain.database),
            (None, None, None)
        );
        let full = target("rediss://app:p%40ss@cache.example:6380/2").unwrap();
        assert_eq!(
            (full.tls, full.host.as_str(), full.port),
            (true, "cache.example", 6380)
        );
        assert_eq!(full.username.as_deref(), Some("app"));
        assert_eq!(
            (full.password.as_deref(), full.database),
            (Some("p@ss"), Some(2))
        );
        let secret = target("redis://:secret@[::1]:7000").unwrap();
        assert_eq!((secret.host.as_str(), secret.port), ("::1", 7000));
        assert_eq!(
            (secret.username, secret.password.as_deref()),
            (None, Some("secret"))
        );
        assert_eq!(
            target("redis://secret@h").unwrap().password.as_deref(),
            Some("secret")
        );
        for wrong in [
            "http://h",
            "redis://",
            "redis://h:port",
            "redis://h/x",
            "redis://h?tls=1",
            "redis://a:%zz@h",
        ] {
            assert!(target(wrong).is_err(), "{wrong}");
        }
    }
}
