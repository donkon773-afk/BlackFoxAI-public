//! Канал между устройствами: Noise IK (X25519, ChaChaPoly, SHA-256) поверх TCP и
//! обнаружение по UDP-широковещанию в своей подсети.
//!
//! Код устройства — открытый ключ X25519 в base64url. Инициатор заранее знает ключ того,
//! к кому подключается (IK), поэтому подменить узел в сети нельзя. Адреса — только частные
//! IPv4 своей подсети или loopback.
//!
//! Перенесено из `onepc/src/wire.rs` (OnePC Plus 1.0) без изменения протокола.
use anyhow::{Result, bail, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD as B64};
use serde::{Serialize, de::DeserializeOwned};
use snow::{Builder, Keypair, TransportState};
use socket2::{Domain, Socket, Type};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpStream, UdpSocket},
    time::Duration,
};

pub type Addr = SocketAddrV4;
pub type Key = [u8; 32];
pub fn code(k: &[u8]) -> String {
    B64.encode(k)
}
pub fn decode(s: &str) -> Result<Key> {
    B64.decode(s.trim())?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Нужен полный код устройства"))
}
/// Новая пара X25519: (закрытый, открытый).
pub fn generate() -> Result<(Vec<u8>, Vec<u8>)> {
    let k = builder(false).generate_keypair()?;
    Ok((k.private, k.public))
}
fn builder(discovery: bool) -> Builder<'static> {
    Builder::new("Noise_IK_25519_ChaChaPoly_SHA256".parse().unwrap()).prologue(if discovery {
        b"OnePC/find/1"
    } else {
        b"OnePC/rpc/1"
    })
}
pub struct Identity {
    pair: Keypair,
    pub addr: Addr,
    prefix: u8,
}
impl Identity {
    /// Постоянная пара ключей из профиля: код устройства не меняется между запусками.
    pub fn with_secret(addr: Addr, prefix: u8, secret: (Vec<u8>, Vec<u8>)) -> Result<Self> {
        ensure!((1..=32).contains(&prefix));
        ensure!(
            secret.0.len() == 32 && secret.1.len() == 32,
            "Повреждён ключ профиля"
        );
        Ok(Self {
            pair: Keypair {
                private: secret.0,
                public: secret.1,
            },
            addr,
            prefix,
        })
    }
    pub fn key(&self) -> Key {
        self.pair.public.as_slice().try_into().unwrap()
    }
    pub fn allows(&self, ip: Ipv4Addr) -> bool {
        let mine = *self.addr.ip();
        if mine.is_loopback() {
            return ip == mine;
        }
        ip.is_private() && (u32::from(mine) ^ u32::from(ip)).leading_zeros() >= self.prefix.into()
    }
    pub fn discover(&self, key: Key, port: u16) -> Result<Addr> {
        let ip = *self.addr.ip();
        let target = if ip.is_loopback() {
            ip
        } else {
            ensure!(self.prefix <= 30, "Используйте адрес");
            Ipv4Addr::from(u32::from(ip) | (u32::MAX >> self.prefix))
        };
        ensure!(self.allows(target), "Используйте адрес в локальной подсети");
        let sock = UdpSocket::bind((ip, 0))?;
        sock.set_broadcast(true)?;
        sock.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut h = builder(true)
            .local_private_key(&self.pair.private)
            .remote_public_key(&key)
            .build_initiator()?;
        let mut buf = [0; 256];
        let n = h.write_message(b"find", &mut buf)?;
        sock.send_to(&buf[..n], (target, port))?;
        let (n, from) = sock.recv_from(&mut buf)?;
        let std::net::SocketAddr::V4(a) = from else {
            bail!("IPv4")
        };
        ensure!(self.allows(*a.ip()) && a.port() == port);
        let mut out = [0; 16];
        let n = h.read_message(&buf[..n], &mut out)?;
        ensure!(&out[..n] == b"here");
        Ok(a)
    }
    pub fn answer(&self, packet: &[u8]) -> Result<Vec<u8>> {
        let mut h = builder(true)
            .local_private_key(&self.pair.private)
            .build_responder()?;
        let mut out = [0; 256];
        let n = h.read_message(packet, &mut out)?;
        ensure!(&out[..n] == b"find");
        let n = h.write_message(b"here", &mut out)?;
        Ok(out[..n].to_vec())
    }
    pub fn connect(&self, addr: Addr, key: Key) -> Result<Channel> {
        ensure!(self.allows(*addr.ip()), "Адрес вне выбранной подсети");
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        socket.bind(&Addr::new(*self.addr.ip(), 0).into())?;
        socket.connect_timeout(&addr.into(), Duration::from_secs(3))?;
        self.handshake(socket.into(), Some(key))
    }
    pub fn handshake(&self, mut stream: TcpStream, target: Option<Key>) -> Result<Channel> {
        stream.set_nonblocking(false)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut buf = [0; 256];
        let b = builder(false).local_private_key(&self.pair.private);
        let mut h = if let Some(ref key) = target {
            b.remote_public_key(key).build_initiator()?
        } else {
            b.build_responder()?
        };
        for _ in 0..2 {
            if h.is_my_turn() {
                let n = h.write_message(&[], &mut buf)?;
                write_packet(&mut stream, &buf[..n])?;
            } else {
                let data = read_packet(&mut stream, 256)?;
                ensure!(h.read_message(&data, &mut buf)? == 0);
            }
        }
        let peer = h.get_remote_static().unwrap().try_into()?;
        if target.is_some() {
            stream.set_read_timeout(Some(Duration::from_secs(100)))?;
        }
        Ok(Channel {
            stream,
            peer,
            noise: h.into_transport_mode()?,
        })
    }
}
fn read_packet(s: &mut TcpStream, max: usize) -> Result<Vec<u8>> {
    let mut size = [0; 2];
    s.read_exact(&mut size)?;
    let n = u16::from_be_bytes(size) as usize;
    ensure!(n > 0 && n <= max);
    let mut data = vec![0; n];
    s.read_exact(&mut data)?;
    Ok(data)
}
fn write_packet(s: &mut TcpStream, data: &[u8]) -> Result<()> {
    s.write_all(&u16::try_from(data.len())?.to_be_bytes())?;
    s.write_all(data)?;
    Ok(())
}
pub struct Channel {
    stream: TcpStream,
    pub peer: Key,
    noise: TransportState,
}
pub const BLOCK: usize = 60 * 1024;
impl Channel {
    pub fn send(&mut self, bytes: &[u8]) -> Result<()> {
        ensure!(bytes.len() <= BLOCK);
        let mut buf = vec![0; bytes.len() + 16];
        let n = self.noise.write_message(bytes, &mut buf)?;
        write_packet(&mut self.stream, &buf[..n])
    }
    pub fn recv(&mut self) -> Result<Vec<u8>> {
        let data = read_packet(&mut self.stream, BLOCK + 16)?;
        let mut out = vec![0; data.len()];
        let n = self.noise.read_message(&data, &mut out)?;
        out.truncate(n);
        Ok(out)
    }
    pub fn set_timeout(&self, read: Duration) -> Result<()> {
        Ok(self.stream.set_read_timeout(Some(read))?)
    }
    /// Двоичное сообщение произвольной длины: длина, затем блоки по 60 КиБ.
    pub fn put_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.send(&(data.len() as u64).to_be_bytes())?;
        for b in data.chunks(BLOCK) {
            self.send(b)?;
        }
        Ok(())
    }
    pub fn get_bytes(&mut self, max: usize) -> Result<Vec<u8>> {
        let bytes = self.recv()?;
        ensure!(bytes.len() == 8);
        let size = u64::from_be_bytes(bytes.try_into().unwrap());
        ensure!(size <= max as u64, "Слишком большое сообщение");
        let mut data = Vec::with_capacity(size as usize);
        while data.len() < size as usize {
            let b = self.recv()?;
            ensure!(!b.is_empty());
            data.extend(b);
        }
        ensure!(data.len() == size as usize);
        Ok(data)
    }
    pub fn put<T: Serialize>(&mut self, value: &T) -> Result<()> {
        self.put_bytes(&serde_json::to_vec(value)?)
    }
    pub fn get<T: DeserializeOwned>(&mut self, max: usize) -> Result<T> {
        Ok(serde_json::from_slice(&self.get_bytes(max)?)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn node() -> Identity {
        Identity::with_secret(Addr::new(Ipv4Addr::LOCALHOST, 0), 32, generate().unwrap()).unwrap()
    }

    #[test]
    fn code_round_trip() {
        let id = node();
        assert_eq!(decode(&code(&id.key())).unwrap(), id.key());
        assert!(decode("короткий").is_err());
    }

    #[test]
    fn handshake_and_messages() {
        let (a, b) = (node(), node());
        let (a_key, b_key) = (a.key(), b.key());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(at) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        let server = std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let mut c = b.handshake(s, None).unwrap();
            let got: Vec<String> = c.get(1 << 20).unwrap();
            c.put(&got.len()).unwrap();
            (c.peer, c.get_bytes(1 << 20).unwrap().len())
        });
        let mut c = a.connect(at, b_key).unwrap();
        assert_eq!(c.peer, b_key);
        c.put(&vec!["x".to_string(); 3]).unwrap();
        let n: usize = c.get(64).unwrap();
        assert_eq!(n, 3);
        c.put_bytes(&vec![7u8; BLOCK * 2 + 5]).unwrap();
        let (peer, size) = server.join().unwrap();
        assert_eq!(peer, a_key);
        assert_eq!(size, BLOCK * 2 + 5);
    }

    #[test]
    fn wrong_key_is_refused() {
        let (a, b, impostor) = (node(), node(), node());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let std::net::SocketAddr::V4(at) = listener.local_addr().unwrap() else {
            unreachable!()
        };
        std::thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let _ = impostor.handshake(s, None);
        });
        // ждём ключ b, а отвечает другой узел: рукопожатие IK не сходится
        assert!(a.connect(at, b.key()).is_err());
    }

    #[test]
    fn subnet_rules() {
        let id = Identity::with_secret(
            Addr::new(Ipv4Addr::new(192, 168, 0, 10), 45321),
            24,
            generate().unwrap(),
        )
        .unwrap();
        assert!(id.allows(Ipv4Addr::new(192, 168, 0, 64)));
        assert!(!id.allows(Ipv4Addr::new(192, 168, 1, 64)));
        assert!(!id.allows(Ipv4Addr::new(8, 8, 8, 8)));
    }
}
