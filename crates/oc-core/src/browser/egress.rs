//! Attachment-scoped browser tunnel egress policy.
//!
//! DNS answers are all checked before connecting and the connection uses those checked socket
//! addresses directly, preventing a second lookup from bypassing the decision.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::TcpStream;

const MANAGEMENT_PORTS: &[u16] = &[
    22, 23, 25, 111, 135, 137, 138, 139, 445, 2375, 2376, 6443, 10250,
];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressClass {
    Public,
    Loopback,
    Private,
    Metadata,
    Reserved,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EgressError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for EgressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for EgressError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAddress {
    pub address: IpAddr,
    pub class: AddressClass,
}

#[derive(Clone)]
pub struct Policy {
    allow_private_lan: bool,
    reserved_local_ports: HashSet<u16>,
    grants: HashMap<String, HashSet<u16>>,
}

impl Default for Policy {
    fn default() -> Self {
        Self::new(read_allow_private_lan(), [])
    }
}

impl Policy {
    pub fn new(
        allow_private_lan: bool,
        reserved_local_ports: impl IntoIterator<Item = u16>,
    ) -> Self {
        Self {
            allow_private_lan,
            reserved_local_ports: reserved_local_ports.into_iter().collect(),
            grants: HashMap::new(),
        }
    }

    pub fn grant(&mut self, host: &str, port: u16, extra_ports: &[u16]) -> Result<(), EgressError> {
        let host = normalize_host(host);
        if host.is_empty() || is_metadata_host(&host) {
            return Err(denied(format!(
                "Cannot grant reserved metadata host: {host}"
            )));
        }
        if let Ok(address) = host.parse::<IpAddr>() {
            let class = classify(address);
            if matches!(class, AddressClass::Metadata | AddressClass::Reserved) {
                return Err(denied(format!("Cannot grant reserved address: {host}")));
            }
        }
        let ports = std::iter::once(port).chain(extra_ports.iter().copied());
        let mut checked = Vec::new();
        for candidate in ports {
            if candidate == 0 {
                return Err(denied("Invalid port in grant: 0"));
            }
            if self.is_reserved_port(candidate) {
                return Err(denied(format!(
                    "Cannot grant protected management port {candidate}."
                )));
            }
            checked.push(candidate);
        }
        self.grants.entry(host).or_default().extend(checked);
        Ok(())
    }

    pub fn evaluate(
        &self,
        host: &str,
        port: u16,
        address: IpAddr,
    ) -> Result<AddressClass, EgressError> {
        let host = normalize_host(host);
        let class = classify(address);
        if is_metadata_host(&host) {
            return Err(denied(format!(
                "Access to metadata host \"{host}\" is blocked by egress policy."
            )));
        }
        if matches!(class, AddressClass::Metadata | AddressClass::Reserved) {
            return Err(denied(format!(
                "Access to {class:?} address {address} is blocked by egress policy."
            )));
        }
        if matches!(class, AddressClass::Loopback | AddressClass::Private) {
            if self.is_reserved_port(port) {
                return Err(denied(format!(
                    "Access to protected local management port {port} is blocked by egress policy."
                )));
            }
            let granted = self
                .grants
                .get(&host)
                .is_some_and(|ports| ports.contains(&port));
            let localhost = host == "localhost"
                || host.ends_with(".localhost")
                || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback());
            if class == AddressClass::Loopback {
                if localhost || granted {
                    return Ok(class);
                }
                return Err(denied(format!(
                    "Blocked DNS rebinding: non-loopback host \"{host}\" resolved to loopback address {address}."
                )));
            }
            if self.allow_private_lan || granted {
                return Ok(class);
            }
            return Err(denied(format!(
                "Access to private network target {host}:{port} ({address}) is blocked by egress policy."
            )));
        }
        Ok(class)
    }

    pub async fn resolve(&self, target: &Target) -> Result<Vec<ResolvedAddress>, EgressError> {
        validate_target(target)?;
        let host = normalize_host(&target.host);
        if is_metadata_host(&host) {
            return Err(denied(format!(
                "Access to metadata host \"{host}\" is blocked by egress policy."
            )));
        }
        let addresses = match host.parse::<IpAddr>() {
            Ok(address) => vec![address],
            Err(_) => tokio::net::lookup_host((host.as_str(), target.port))
                .await
                .map_err(|_| EgressError {
                    code: "CONNECT_FAILED",
                    message: format!("Could not resolve target host: {host}"),
                })?
                .map(|socket| socket.ip())
                .collect(),
        };
        if addresses.is_empty() {
            return Err(EgressError {
                code: "CONNECT_FAILED",
                message: format!("Could not resolve target host: {host}"),
            });
        }
        let mut verified = Vec::with_capacity(addresses.len());
        for address in addresses {
            let class = self.evaluate(&host, target.port, address)?;
            verified.push(ResolvedAddress { address, class });
        }
        Ok(verified)
    }

    pub async fn connect(&self, target: &Target) -> Result<TcpStream, EgressError> {
        let resolved = self.resolve(target).await?;
        let mut last_error = None;
        for item in resolved {
            let socket = SocketAddr::new(item.address, target.port);
            match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(socket)).await {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Ok(Err(error)) => last_error = Some(error.to_string()),
                Err(_) => {
                    return Err(EgressError {
                        code: "CONNECT_FAILED",
                        message: "Browser tunnel target connection timed out.".into(),
                    });
                }
            }
        }
        Err(EgressError {
            code: "CONNECT_FAILED",
            message: last_error
                .map(|error| format!("Browser tunnel target connection failed: {error}"))
                .unwrap_or_else(|| "Could not connect to browser tunnel target.".into()),
        })
    }

    fn is_reserved_port(&self, port: u16) -> bool {
        MANAGEMENT_PORTS.contains(&port) || self.reserved_local_ports.contains(&port)
    }
}

fn validate_target(target: &Target) -> Result<(), EgressError> {
    if target.port == 0
        || target.host.is_empty()
        || target.host.len() > 253
        || !target
            .host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'%' | b'-'))
    {
        return Err(denied("Invalid browser tunnel target."));
    }
    Ok(())
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn is_metadata_host(host: &str) -> bool {
    matches!(
        host,
        "metadata"
            | "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "instance-data.ec2.internal"
            | "metadata.azure.internal"
            | "metadata.packet.net"
            | "metadata.platformequinix.com"
    ) || host.ends_with(".metadata.google.internal")
}

fn classify(address: IpAddr) -> AddressClass {
    match address {
        IpAddr::V4(ip) => classify_v4(ip),
        IpAddr::V6(ip) => classify_v6(ip),
    }
}

fn ipv4_in_prefix(address: Ipv4Addr, network: Ipv4Addr, prefix: u32) -> bool {
    let mask = u32::MAX << (32 - prefix);
    u32::from(address) & mask == u32::from(network) & mask
}

fn ipv6_in_prefix(address: Ipv6Addr, network: Ipv6Addr, prefix: u32) -> bool {
    let mask = u128::MAX << (128 - prefix);
    u128::from(address) & mask == u128::from(network) & mask
}

fn classify_v4(ip: Ipv4Addr) -> AddressClass {
    if ipv4_in_prefix(ip, Ipv4Addr::new(169, 254, 0, 0), 16)
        || ip == Ipv4Addr::new(100, 100, 100, 200)
    {
        return AddressClass::Metadata;
    }
    if ipv4_in_prefix(ip, Ipv4Addr::new(127, 0, 0, 0), 8) {
        return AddressClass::Loopback;
    }
    if ipv4_in_prefix(ip, Ipv4Addr::new(10, 0, 0, 0), 8)
        || ipv4_in_prefix(ip, Ipv4Addr::new(172, 16, 0, 0), 12)
        || ipv4_in_prefix(ip, Ipv4Addr::new(192, 168, 0, 0), 16)
        || ipv4_in_prefix(ip, Ipv4Addr::new(100, 64, 0, 0), 10)
    {
        return AddressClass::Private;
    }
    // IANA special-purpose, documentation, benchmarking, multicast and reserved blocks are
    // deliberately denied rather than treated as public egress destinations.
    let reserved = [
        (Ipv4Addr::new(0, 0, 0, 0), 8),
        (Ipv4Addr::new(192, 0, 0, 0), 24),
        (Ipv4Addr::new(192, 0, 2, 0), 24),
        (Ipv4Addr::new(192, 88, 99, 0), 24),
        (Ipv4Addr::new(198, 18, 0, 0), 15),
        (Ipv4Addr::new(198, 51, 100, 0), 24),
        (Ipv4Addr::new(203, 0, 113, 0), 24),
        (Ipv4Addr::new(224, 0, 0, 0), 4),
        (Ipv4Addr::new(240, 0, 0, 0), 4),
    ];
    if reserved
        .iter()
        .any(|(network, prefix)| ipv4_in_prefix(ip, *network, *prefix))
    {
        return AddressClass::Reserved;
    }
    AddressClass::Public
}

fn classify_v6(ip: Ipv6Addr) -> AddressClass {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return classify_v4(mapped);
    }
    if ip.is_unspecified() {
        return AddressClass::Reserved;
    }
    if ip.is_loopback() {
        return AddressClass::Loopback;
    }
    let octets = ip.octets();
    if ipv6_in_prefix(ip, Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10)
        || (octets[0] == 0xfd && octets[14] == 0x02 && octets[15] == 0x54)
    {
        return AddressClass::Metadata;
    }
    if ipv6_in_prefix(ip, Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7) {
        return AddressClass::Private;
    }
    // Non-global special-purpose IPv6 ranges, including documentation and deprecated transition
    // mechanisms. The well-known 64:ff9b::/96 translation prefix is handled below by its IPv4.
    let reserved = [
        (Ipv6Addr::UNSPECIFIED, 96),
        (Ipv6Addr::new(0x0064, 0xff9b, 1, 0, 0, 0, 0, 0), 48),
        (Ipv6Addr::new(0x0100, 0, 0, 0, 0, 0, 0, 0), 64),
        (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
        (Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0), 32),
        (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),
        (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),
        (Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10),
        (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
    ];
    if reserved
        .iter()
        .any(|(network, prefix)| ipv6_in_prefix(ip, *network, *prefix))
    {
        return AddressClass::Reserved;
    }
    if octets[0] == 0x20 && octets[1] == 0x02 {
        return classify_v4(Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]));
    }
    if octets[0] == 0x00
        && octets[1] == 0x64
        && octets[2] == 0xff
        && octets[3] == 0x9b
        && octets[4..12].iter().all(|b| *b == 0)
    {
        return classify_v4(Ipv4Addr::new(
            octets[12], octets[13], octets[14], octets[15],
        ));
    }
    AddressClass::Public
}

fn denied(message: impl Into<String>) -> EgressError {
    EgressError {
        code: "POLICY_DENIED",
        message: message.into(),
    }
}

fn read_allow_private_lan() -> bool {
    std::env::var("OPENCODE_BROWSER_ALLOW_PRIVATE_LAN")
        .ok()
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_classes_cover_metadata_private_loopback_and_public() {
        assert_eq!(
            classify("169.254.169.254".parse().unwrap()),
            AddressClass::Metadata
        );
        assert_eq!(
            classify("100.100.100.200".parse().unwrap()),
            AddressClass::Metadata
        );
        assert_eq!(
            classify("127.0.0.1".parse().unwrap()),
            AddressClass::Loopback
        );
        assert_eq!(classify("10.0.0.1".parse().unwrap()), AddressClass::Private);
        assert_eq!(classify("8.8.8.8".parse().unwrap()), AddressClass::Public);
        assert_eq!(
            classify("::ffff:127.0.0.1".parse().unwrap()),
            AddressClass::Loopback
        );
        assert_eq!(
            classify("64:ff9b::a00:1".parse().unwrap()),
            AddressClass::Private
        );
    }

    #[test]
    fn documentation_benchmark_and_special_ranges_are_reserved() {
        for address in [
            "0.1.2.3",
            "192.0.2.1",
            "192.88.99.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "240.0.0.1",
            "2001:db8::1",
            "3fff::1",
            "2002:0808:0808::1",
            "fec0::1",
            "ff02::1",
            "64:ff9b:1::1",
            "100::1",
            "2001:2::1",
        ] {
            assert_eq!(
                classify(address.parse().unwrap()),
                AddressClass::Reserved,
                "{address}"
            );
        }
        assert_eq!(
            classify("2606:4700:4700::1111".parse().unwrap()),
            AddressClass::Public
        );
    }

    #[test]
    fn loopback_and_private_require_grants_and_protected_ports_never_grant() {
        let mut policy = Policy::new(false, [4096]);
        assert!(
            policy
                .evaluate("preview.internal", 5173, "127.0.0.1".parse().unwrap())
                .is_err()
        );
        policy.grant("preview.internal", 5173, &[24678]).unwrap();
        assert!(
            policy
                .evaluate("preview.internal", 5173, "127.0.0.1".parse().unwrap())
                .is_ok()
        );
        assert!(
            policy
                .evaluate("preview.internal", 4096, "127.0.0.1".parse().unwrap())
                .is_err()
        );
        assert!(policy.grant("preview.internal", 22, &[]).is_err());
        assert!(policy.grant("169.254.169.254", 80, &[]).is_err());
    }

    #[test]
    fn metadata_hosts_and_mixed_dns_answers_are_not_granted_by_private_flag() {
        let policy = Policy::new(true, []);
        assert!(
            policy
                .evaluate("metadata.google.internal", 80, "8.8.8.8".parse().unwrap())
                .is_err()
        );
        assert!(
            policy
                .evaluate("mixed.example", 80, "127.0.0.1".parse().unwrap())
                .is_err()
        );
    }
}
