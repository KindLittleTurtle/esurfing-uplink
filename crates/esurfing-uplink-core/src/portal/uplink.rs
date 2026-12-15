//! One socket policy for TCP checks, HTTP requests and TLS, including redirects.
//! The portal's wlanuserip can differ from the address assigned to the NIC.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, Type};
use ureq::config::{Config, IpFamily};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, LazyBuffers, NextTimeout, RustlsConnector, Transport,
};

use crate::netif::Info;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Uplink {
    pub(super) ip: String,
    interface: String,
}

impl From<&Info> for Uplink {
    fn from(info: &Info) -> Self {
        Self {
            ip: info.ipv4.clone(),
            interface: info.interface.clone(),
        }
    }
}

impl Uplink {
    pub(super) fn source(ip: &str) -> Self {
        Self {
            ip: ip.trim().to_owned(),
            interface: String::new(),
        }
    }

    pub(super) fn agent(&self, timeout: Duration, redirects: u32) -> ureq::Agent {
        let family = match self.ip.parse::<IpAddr>() {
            Ok(IpAddr::V4(_)) => IpFamily::Ipv4Only,
            Ok(IpAddr::V6(_)) => IpFamily::Ipv6Only,
            Err(_) => IpFamily::Any,
        };
        let config = Config::builder()
            .proxy(None)
            .ip_family(family)
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .max_redirects(redirects)
            .max_idle_connections(0)
            .build();
        let connector = Dialer(self.clone()).chain(RustlsConnector::default());
        ureq::Agent::with_parts(config, connector, DefaultResolver::default())
    }

    pub fn tcp_probe(&self, host: &str, timeout: Duration) -> io::Result<()> {
        self.connect(
            host.to_socket_addrs()?,
            (!timeout.is_zero()).then_some(timeout),
        )?;
        Ok(())
    }

    fn connect(
        &self,
        addrs: impl Iterator<Item = SocketAddr>,
        timeout: Option<Duration>,
    ) -> io::Result<TcpStream> {
        let local = if self.ip.is_empty() && self.interface.is_empty() {
            None
        } else {
            let ip = self
                .ip
                .parse::<IpAddr>()
                .ok()
                .filter(|ip| !ip.is_unspecified())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "invalid uplink address")
                })?;
            Some(SocketAddr::new(ip, 0))
        };
        let started = Instant::now();
        let mut last = io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "no matching destination address",
        );
        for remote in addrs {
            if local.is_some_and(|ip| ip.is_ipv4() != remote.is_ipv4()) {
                continue;
            }
            let socket = Socket::new(
                Domain::for_address(remote),
                Type::STREAM,
                Some(Protocol::TCP),
            )?;
            // Two WANs can share the same subnet and gateway. Source binding
            // alone does not select the outgoing device on Linux.
            #[cfg(target_os = "linux")]
            if !self.interface.is_empty() {
                socket.bind_device(Some(self.interface.as_bytes()))?;
            }
            if let Some(addr) = local {
                socket.bind(&addr.into())?;
            }
            let result = match timeout {
                Some(limit) => {
                    let left = limit.saturating_sub(started.elapsed());
                    if left.is_zero() {
                        return Err(io::ErrorKind::TimedOut.into());
                    }
                    socket.connect_timeout(&remote.into(), left)
                }
                None => socket.connect(&remote.into()),
            };
            match result {
                Ok(()) => return Ok(socket.into()),
                Err(err) => last = err,
            }
        }
        Err(last)
    }
}

#[derive(Debug)]
struct Dialer(Uplink);

impl Connector for Dialer {
    type Out = Stream;

    fn connect(
        &self,
        details: &ConnectionDetails,
        _: Option<()>,
    ) -> Result<Option<Stream>, ureq::Error> {
        let timeout = details.timeout.not_zero().map(|t| *t);
        let stream = self.0.connect(details.addrs.iter().copied(), timeout)?;
        stream.set_nodelay(details.config.no_delay())?;
        let buffers = LazyBuffers::new(
            details.config.input_buffer_size(),
            details.config.output_buffer_size(),
        );
        Ok(Some(Stream { stream, buffers }))
    }
}

#[derive(Debug)]
struct Stream {
    stream: TcpStream,
    buffers: LazyBuffers,
}

impl Transport for Stream {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.stream
            .set_write_timeout(timeout.not_zero().map(|t| *t))?;
        self.stream.write_all(&self.buffers.output()[..amount])?;
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        self.stream
            .set_read_timeout(timeout.not_zero().map(|t| *t))?;
        let n = self.stream.read(self.buffers.input_append_buf())?;
        self.buffers.input_appended(n);
        Ok(n != 0)
    }

    fn is_open(&mut self) -> bool {
        // Portal requests are short lived. Never reuse an idle socket after a route change.
        false
    }
}

pub(super) type Response = ureq::http::Response<ureq::Body>;

pub(super) fn header<'a>(response: &'a Response, name: &str) -> Option<&'a str> {
    response.headers().get(name)?.to_str().ok()
}
