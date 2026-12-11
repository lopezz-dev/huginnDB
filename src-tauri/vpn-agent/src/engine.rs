//! The engine: a TCP/IP stack (smoltcp) on the address the VPN pushed, and the
//! local forwards that carry connections into it.
//!
//! It runs on the main thread. Packets out of the tunnel arrive on a channel;
//! packets into it go through [`Remote::send`], which drops them while no
//! tunnel is up, the way a network drops them during a reconnection: TCP
//! retransmits, and a connection survives a short outage.

use crate::ffi::Remote;
use crate::shared::Core;
use huginndb_vpn_protocol::{Event, Level, VpnState};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, Device, DeviceCapabilities, Medium};
use smoltcp::socket::{dns, tcp};
use smoltcp::time::{Duration as NetDuration, Instant};
use smoltcp::wire::{DnsQueryType, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};
use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant as StdInstant};

/// What the rest of the agent tells the engine.
pub enum EngineMsg {
    /// The tunnel is configured (again).
    TunUp(TunConfig),
    Forward {
        id: u32,
        host: String,
        port: u16,
    },
    CloseForward {
        id: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunConfig {
    pub ip: Ipv4Addr,
    pub prefix: u8,
    pub mtu: usize,
    pub dns: Vec<Ipv4Addr>,
}

/// How long a connection through the tunnel may go without hearing from the
/// other end before it is dropped. Keep-alives keep an idle one well inside it.
const TCP_TIMEOUT: NetDuration = NetDuration::from_secs(90);
const TCP_KEEP_ALIVE: NetDuration = NetDuration::from_secs(15);
const TCP_BUFFER: usize = 256 * 1024;

/// How long a round waits for a packet from the tunnel. A packet ends the wait
/// at once, so these only bound how late the engine notices a local client
/// that wrote or connected: soon after bytes moved, when the next ones are
/// likely; less often while connections sit open and idle, as a pooled
/// database connection does for hours; least while there are none.
const BUSY_WAIT: Duration = Duration::from_millis(1);
const OPEN_WAIT: Duration = Duration::from_millis(10);
const IDLE_WAIT: Duration = Duration::from_millis(50);
/// How long after bytes last moved the engine counts as busy.
const BUSY_FOR: Duration = Duration::from_millis(200);
/// Bytes read from the tunnel and waiting for a slow local client. Past this,
/// the engine stops reading and TCP's window holds the sender back.
const TO_LOCAL_LIMIT: usize = TCP_BUFFER;

pub fn run(core: &'static Core, packets: Receiver<Vec<u8>>, msgs: Receiver<EngineMsg>) {
    let mut engine = Engine::new(core, packets);
    while !core.finished() {
        loop {
            match msgs.try_recv() {
                Ok(msg) => engine.handle(msg),
                Err(TryRecvError::Empty) => break,
                // Every sender is gone: nothing can reach the engine again.
                Err(TryRecvError::Disconnected) => return,
            }
        }
        engine.round();
    }
}

// ------------------------------------------------------------ the device ----

/// The tunnel as smoltcp sees it: an IP-level link.
struct TunnelDevice {
    packets: Receiver<Vec<u8>>,
    queue: VecDeque<Vec<u8>>,
    remote: &'static Remote,
    mtu: usize,
}

impl TunnelDevice {
    /// Waits up to `timeout` for a packet from the tunnel.
    fn wait(&mut self, timeout: Duration) {
        if !self.queue.is_empty() {
            return;
        }
        match self.packets.recv_timeout(timeout) {
            Ok(packet) => self.queue.push_back(packet),
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
        }
    }
}

struct RxToken(Vec<u8>);
struct TxToken(&'static Remote);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for TxToken {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut packet = vec![0u8; len];
        let result = f(&mut packet);
        self.0.send(&packet);
        result
    }
}

impl Device for TunnelDevice {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken;

    fn receive(&mut self, _: Instant) -> Option<(RxToken, TxToken)> {
        while let Ok(packet) = self.packets.try_recv() {
            self.queue.push_back(packet);
        }
        self.queue
            .pop_front()
            .map(|packet| (RxToken(packet), TxToken(self.remote)))
    }

    fn transmit(&mut self, _: Instant) -> Option<TxToken> {
        Some(TxToken(self.remote))
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

// ------------------------------------------------------------ the engine ----

struct Engine {
    core: &'static Core,
    device: TunnelDevice,
    /// The stack, once the tunnel has come up.
    net: Option<Net>,
    sockets: SocketSet<'static>,
    forwards: HashMap<u32, Forward>,
    pairs: HashMap<SocketHandle, Pair>,
    clock: StdInstant,
    /// When bytes last moved through a pair.
    last_moved: StdInstant,
    next_port: u16,
    buf: Vec<u8>,
}

struct Net {
    iface: Interface,
    config: TunConfig,
    /// Absent when the VPN pushed no DNS server.
    dns: Option<SocketHandle>,
}

struct Forward {
    listener: TcpListener,
    port: u16,
    target: Target,
}

enum Target {
    Ip(Ipv4Addr),
    /// A host name not resolved yet; `query` is the lookup in flight.
    Name {
        host: String,
        query: Option<dns::QueryHandle>,
    },
}

/// One local connection and the connection through the tunnel it is joined to.
struct Pair {
    forward: u32,
    stream: TcpStream,
    /// Read from the tunnel, not yet written to the local client.
    to_local: Vec<u8>,
    local_eof: bool,
}

impl Engine {
    fn new(core: &'static Core, packets: Receiver<Vec<u8>>) -> Self {
        let clock = StdInstant::now();
        Self {
            core,
            device: TunnelDevice {
                packets,
                queue: VecDeque::new(),
                remote: &core.remote,
                mtu: 1500,
            },
            net: None,
            sockets: SocketSet::new(vec![]),
            forwards: HashMap::new(),
            pairs: HashMap::new(),
            clock,
            last_moved: clock,
            next_port: 49152 + (seed() % 16000) as u16,
            buf: vec![0u8; 16 * 1024],
        }
    }

    fn now(&self) -> Instant {
        Instant::from_micros(self.clock.elapsed().as_micros() as i64)
    }

    fn handle(&mut self, msg: EngineMsg) {
        match msg {
            EngineMsg::TunUp(config) => self.tun_up(config),
            EngineMsg::Forward { id, host, port } => self.open_forward(id, host, port),
            EngineMsg::CloseForward { id } => self.close_forward(id),
        }
    }

    fn tun_up(&mut self, config: TunConfig) {
        let same_address = self
            .net
            .as_ref()
            .is_some_and(|net| net.config.ip == config.ip && net.config.prefix == config.prefix);
        if same_address {
            // A reconnection that kept the address: connections through the
            // tunnel are still valid, so keep the stack and only take the new
            // MTU and DNS servers.
            self.device.mtu = config.mtu;
            let net = self.net.as_mut().expect("checked above");
            if net.config.dns != config.dns {
                if let Some(handle) = net.dns {
                    self.sockets
                        .get_mut::<dns::Socket>(handle)
                        .update_servers(&dns_servers(&config.dns));
                }
            }
            net.config = config;
        } else {
            self.rebuild(config);
        }
        let ip = self
            .net
            .as_ref()
            .map(|net| net.config.ip)
            .expect("just set");
        self.core.out.state(VpnState::Up { ip });
        self.resolve_pending();
    }

    /// A new stack on a new address. Connections made on the old one cannot
    /// survive it.
    fn rebuild(&mut self, config: TunConfig) {
        for (handle, pair) in self.pairs.drain() {
            let _ = pair.stream.shutdown(Shutdown::Both);
            self.sockets.remove(handle);
        }
        if let Some(old) = self.net.take() {
            if let Some(handle) = old.dns {
                self.sockets.remove(handle);
            }
        }
        for forward in self.forwards.values_mut() {
            if let Target::Name { query, .. } = &mut forward.target {
                *query = None;
            }
        }

        self.device.mtu = config.mtu;
        let mut iface_config = Config::new(HardwareAddress::Ip);
        iface_config.random_seed = seed();
        let now = self.now();
        let mut iface = Interface::new(iface_config, &mut self.device, now);
        let ip = config.ip.octets();
        iface.update_ip_addrs(|addrs| {
            addrs
                .push(IpCidr::new(
                    IpAddress::v4(ip[0], ip[1], ip[2], ip[3]),
                    config.prefix,
                ))
                .expect("one address fits");
        });
        let gateway = gateway_for(config.ip, config.prefix).octets();
        iface
            .routes_mut()
            .add_default_ipv4_route(Ipv4Address::new(
                gateway[0], gateway[1], gateway[2], gateway[3],
            ))
            .expect("one route fits");

        let dns = (!config.dns.is_empty()).then(|| {
            self.sockets
                .add(dns::Socket::new(&dns_servers(&config.dns), Vec::new()))
        });
        self.net = Some(Net { iface, config, dns });
    }

    fn open_forward(&mut self, id: u32, host: String, port: u16) {
        if self.forwards.contains_key(&id) {
            self.forward_failed(id, format!("forward {id} is already open"));
            return;
        }
        let target = match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(ip)) => Target::Ip(ip),
            Ok(IpAddr::V6(_)) => {
                self.forward_failed(id, "IPv6 addresses are not supported inside the VPN".into());
                return;
            }
            Err(_) => Target::Name { host, query: None },
        };
        let listener = match TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|l| {
            l.set_nonblocking(true)?;
            Ok(l)
        }) {
            Ok(listener) => listener,
            Err(e) => {
                self.forward_failed(id, format!("could not open a local port: {e}"));
                return;
            }
        };
        let ready = matches!(target, Target::Ip(_));
        self.forwards.insert(
            id,
            Forward {
                listener,
                port,
                target,
            },
        );
        if ready {
            self.forwarding(id);
        } else {
            self.resolve_pending();
        }
    }

    fn close_forward(&mut self, id: u32) {
        if let Some(forward) = self.forwards.remove(&id) {
            if let (Target::Name { query: Some(q), .. }, Some(Net { dns: Some(dns), .. })) =
                (forward.target, &self.net)
            {
                self.sockets.get_mut::<dns::Socket>(*dns).cancel_query(q);
            }
        }
        let closed: Vec<_> = self
            .pairs
            .iter()
            .filter(|(_, pair)| pair.forward == id)
            .map(|(handle, _)| *handle)
            .collect();
        for handle in closed {
            if let Some(pair) = self.pairs.remove(&handle) {
                let _ = pair.stream.shutdown(Shutdown::Both);
            }
            self.sockets.get_mut::<tcp::Socket>(handle).abort();
            self.sockets.remove(handle);
        }
    }

    /// Start the lookups that can start: the tunnel is up and has DNS.
    fn resolve_pending(&mut self) {
        let Some(net) = &mut self.net else { return };
        let mut failed = Vec::new();
        for (id, forward) in &mut self.forwards {
            let Target::Name { host, query } = &mut forward.target else {
                continue;
            };
            if query.is_some() {
                continue;
            }
            let Some(dns) = net.dns else {
                failed.push((
                    *id,
                    format!("the VPN pushed no DNS server, so {host} cannot be resolved inside it; use its IP address"),
                ));
                continue;
            };
            match self.sockets.get_mut::<dns::Socket>(dns).start_query(
                net.iface.context(),
                host,
                DnsQueryType::A,
            ) {
                Ok(handle) => *query = Some(handle),
                Err(e) => failed.push((*id, format!("cannot look up {host}: {e:?}"))),
            }
        }
        for (id, reason) in failed {
            self.forwards.remove(&id);
            self.forward_failed(id, reason);
        }
    }

    /// Collect the lookups that finished.
    fn collect_lookups(&mut self) {
        let Some(Net { dns: Some(dns), .. }) = &self.net else {
            return;
        };
        let socket = self.sockets.get_mut::<dns::Socket>(*dns);
        let mut done = Vec::new();
        for (id, forward) in &mut self.forwards {
            let Target::Name {
                host,
                query: Some(q),
            } = &forward.target
            else {
                continue;
            };
            match socket.get_query_result(*q) {
                Err(dns::GetQueryResultError::Pending) => {}
                Ok(addrs) => {
                    let ip = addrs.iter().find_map(|a| match a {
                        IpAddress::Ipv4(v4) => Some(Ipv4Addr::from(v4.octets())),
                        #[allow(unreachable_patterns)]
                        _ => None,
                    });
                    match ip {
                        Some(ip) => {
                            self.core
                                .out
                                .log(Level::Debug, format!("{host} is {ip} inside the VPN"));
                            forward.target = Target::Ip(ip);
                            done.push((*id, None));
                        }
                        None => done.push((
                            *id,
                            Some(format!("{host} has no IPv4 address inside the VPN")),
                        )),
                    }
                }
                Err(dns::GetQueryResultError::Failed) => done.push((
                    *id,
                    Some(format!(
                        "{host} could not be resolved through the VPN's DNS"
                    )),
                )),
            }
        }
        for (id, failure) in done {
            match failure {
                None => self.forwarding(id),
                Some(reason) => {
                    self.forwards.remove(&id);
                    self.forward_failed(id, reason);
                }
            }
        }
    }

    fn forwarding(&self, id: u32) {
        let local_port = self.forwards[&id]
            .listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(0);
        self.core.out.emit(&Event::Forwarding { id, local_port });
    }

    fn forward_failed(&self, id: u32, reason: String) {
        self.core.out.emit(&Event::ForwardFailed { id, reason });
    }

    /// Take the new local connections, each joined to a new connection
    /// through the tunnel. Before the tunnel is up or the target is known,
    /// a connection is refused at once rather than left hanging.
    fn accept(&mut self) {
        let up = self.net.is_some();
        let mut joined = Vec::new();
        for (id, forward) in &self.forwards {
            while let Ok((stream, _)) = forward.listener.accept() {
                match &forward.target {
                    Target::Ip(ip) if up => joined.push((*id, stream, *ip, forward.port)),
                    _ => {
                        let _ = stream.shutdown(Shutdown::Both);
                    }
                }
            }
        }
        for (id, stream, ip, port) in joined {
            self.join(id, stream, ip, port);
        }
    }

    fn join(&mut self, forward: u32, stream: TcpStream, ip: Ipv4Addr, port: u16) {
        let Some(net) = &mut self.net else { return };
        if stream.set_nonblocking(true).is_err() {
            return;
        }
        let _ = stream.set_nodelay(true);
        let mut socket = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
            tcp::SocketBuffer::new(vec![0; TCP_BUFFER]),
        );
        socket.set_timeout(Some(TCP_TIMEOUT));
        socket.set_keep_alive(Some(TCP_KEEP_ALIVE));
        socket.set_nagle_enabled(false);
        self.next_port = if self.next_port >= 65000 {
            49152
        } else {
            self.next_port + 1
        };
        let o = ip.octets();
        let remote = IpEndpoint::new(IpAddress::v4(o[0], o[1], o[2], o[3]), port);
        if let Err(e) = socket.connect(net.iface.context(), remote, self.next_port) {
            self.core.out.log(
                Level::Warn,
                format!("could not open a connection to {ip}:{port}: {e}"),
            );
            let _ = stream.shutdown(Shutdown::Both);
            return;
        }
        let handle = self.sockets.add(socket);
        self.pairs.insert(
            handle,
            Pair {
                forward,
                stream,
                to_local: Vec::new(),
                local_eof: false,
            },
        );
    }

    /// Move bytes both ways and retire the pairs both ends have closed.
    /// Returns whether any byte moved.
    fn pump(&mut self) -> bool {
        let mut moved = false;
        let mut done = Vec::new();
        for (handle, pair) in &mut self.pairs {
            let socket = self.sockets.get_mut::<tcp::Socket>(*handle);
            // tunnel -> local
            while socket.can_recv() && pair.to_local.len() < TO_LOCAL_LIMIT {
                match socket.recv_slice(&mut self.buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        moved = true;
                        pair.to_local.extend_from_slice(&self.buf[..n]);
                    }
                }
            }
            if !pair.to_local.is_empty() {
                match pair.stream.write(&pair.to_local) {
                    Ok(n) => {
                        pair.to_local.drain(..n);
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(_) => {
                        pair.to_local.clear();
                        socket.abort();
                    }
                }
            }
            // local -> tunnel
            if !pair.local_eof && socket.can_send() {
                let room = socket.send_capacity() - socket.send_queue();
                let want = room.min(self.buf.len());
                if want > 0 {
                    match pair.stream.read(&mut self.buf[..want]) {
                        Ok(0) => {
                            pair.local_eof = true;
                            socket.close();
                        }
                        Ok(n) => {
                            moved = true;
                            let _ = socket.send_slice(&self.buf[..n]);
                        }
                        Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                        Err(_) => {
                            pair.local_eof = true;
                            socket.close();
                        }
                    }
                }
            }
            // `may_recv()` is false in SynSent too, so judge by the state.
            use tcp::State as S;
            let state = socket.state();
            let peer_finished = matches!(
                state,
                S::CloseWait | S::LastAck | S::Closing | S::TimeWait | S::Closed
            );
            if peer_finished && !socket.can_recv() && pair.to_local.is_empty() {
                let _ = pair.stream.shutdown(Shutdown::Write);
            }
            if matches!(state, S::Closed | S::TimeWait) && pair.to_local.is_empty() {
                let _ = pair.stream.shutdown(Shutdown::Both);
                done.push(*handle);
            }
        }
        for handle in done {
            self.pairs.remove(&handle);
            self.sockets.remove(handle);
        }
        moved
    }

    /// One round: take connections, run the stack, move bytes, then wait for
    /// the next packet or the stack's next deadline.
    fn round(&mut self) {
        self.accept();
        if self.net.is_some() {
            self.poll();
            if self.pump() {
                self.last_moved = StdInstant::now();
            }
            self.collect_lookups();
        }
        let mut wait = if self.pairs.is_empty() {
            IDLE_WAIT
        } else if self.last_moved.elapsed() < BUSY_FOR {
            BUSY_WAIT
        } else {
            OPEN_WAIT
        };
        if let Some(delay) = self.poll() {
            wait = wait.min(delay);
        }
        self.device.wait(wait.max(Duration::from_micros(100)));
    }

    /// Runs the stack once; returns how soon it wants to run again.
    fn poll(&mut self) -> Option<Duration> {
        let now = self.now();
        let net = self.net.as_mut()?;
        net.iface.poll(now, &mut self.device, &mut self.sockets);
        net.iface
            .poll_delay(now, &self.sockets)
            .map(|delay| Duration::from_micros(delay.total_micros()))
    }
}

/// The route out of the tunnel's subnet. On an IP-level link the gateway is
/// never resolved, so any address in the subnet other than ours carries the
/// packets into the tunnel; the first one is as good as any.
fn gateway_for(ip: Ipv4Addr, prefix: u8) -> Ipv4Addr {
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    let net = u32::from(ip) & mask;
    let first = Ipv4Addr::from(net.wrapping_add(1));
    if first == ip {
        Ipv4Addr::from(net.wrapping_add(2))
    } else {
        first
    }
}

fn dns_servers(servers: &[Ipv4Addr]) -> Vec<IpAddress> {
    servers
        .iter()
        .map(|s| {
            let o = s.octets();
            IpAddress::v4(o[0], o[1], o[2], o[3])
        })
        .collect()
}

/// Seeds smoltcp's choices (initial sequence numbers, the first local port).
fn seed() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is keyed from the operating system's random source.
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gateway_is_in_the_subnet_and_never_our_own_address() {
        assert_eq!(
            gateway_for(Ipv4Addr::new(10, 8, 0, 6), 24),
            Ipv4Addr::new(10, 8, 0, 1)
        );
        assert_eq!(
            gateway_for(Ipv4Addr::new(10, 8, 0, 1), 24),
            Ipv4Addr::new(10, 8, 0, 2)
        );
        assert_eq!(
            gateway_for(Ipv4Addr::new(172, 16, 5, 9), 16),
            Ipv4Addr::new(172, 16, 0, 1)
        );
        assert_eq!(
            gateway_for(Ipv4Addr::new(10, 8, 0, 6), 30),
            Ipv4Addr::new(10, 8, 0, 5)
        );
    }
}
