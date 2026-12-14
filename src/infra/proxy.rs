//! IP do cliente atras de proxy reverso (nginx, IIS, Caddy).
//!
//! `X-Forwarded-For` so vale quando quem conectou e um proxy confiavel (`trusted_proxies`):
//! o IP do cliente e a entrada mais a direita que nao seja proxy confiavel. Sem proxy confiavel,
//! vale o IP de quem conectou (o cabecalho pode ser forjado por qualquer um).

use axum::http::HeaderMap;
use std::net::{IpAddr, SocketAddr};

/// IP unico ou faixa CIDR (ex.: `127.0.0.1`, `10.0.0.0/8`, `fd00::/8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct IpNet {
    addr: IpAddr,
    prefix: u8,
}

impl IpNet {
    /// Le `ip` ou `ip/prefixo`. Bits de host alem do prefixo sao ignorados (como no nginx).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text, None),
        };
        let addr: IpAddr = addr.parse().ok()?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => max,
            Some(prefix) => {
                if prefix.is_empty()
                    || prefix.len() > 3
                    || !prefix.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return None;
                }
                prefix.parse::<u8>().ok().filter(|prefix| *prefix <= max)?
            }
        };
        // IPv4 mapeado em IPv6 (::ffff:a.b.c.d) vira IPv4, como o IP de quem conecta.
        if let IpAddr::V6(v6) = addr
            && let Some(v4) = v6.to_ipv4_mapped()
            && prefix >= 96
        {
            return Some(Self {
                addr: IpAddr::V4(v4),
                prefix: prefix - 96,
            });
        }
        Some(Self { addr, prefix })
    }

    pub(crate) fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                same_prefix(u32::from(net).into(), u32::from(ip).into(), 32, self.prefix)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                same_prefix(u128::from(net), u128::from(ip), 128, self.prefix)
            }
            _ => false,
        }
    }
}

fn same_prefix(net: u128, ip: u128, bits: u32, prefix: u8) -> bool {
    let shift = bits - u32::from(prefix);
    net.checked_shr(shift).unwrap_or(0) == ip.checked_shr(shift).unwrap_or(0)
}

/// Separa as entradas validas das invalidas (as invalidas voltam para o aviso no log).
pub(crate) fn parse_list(items: &[String]) -> (Vec<IpNet>, Vec<&str>) {
    let mut nets = Vec::new();
    let mut invalid = Vec::new();
    for item in items {
        match IpNet::parse(item) {
            Some(net) => nets.push(net),
            None => invalid.push(item.as_str()),
        }
    }
    (nets, invalid)
}

/// Entrada do `X-Forwarded-For`: IP puro ou com porta (o IIS/ARR manda `1.2.3.4:5678`).
fn parse_hop(hop: &str) -> Option<IpAddr> {
    let hop = hop.trim();
    hop.parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
        .or_else(|| hop.strip_prefix('[')?.strip_suffix(']')?.parse().ok())
        .map(|ip| ip.to_canonical())
}

/// IP de quem fez a requisicao: o do peer, ou o do `X-Forwarded-For` quando o peer e proxy confiavel.
pub(crate) fn client_ip(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let is_trusted = |ip: IpAddr| trusted.iter().any(|net| net.contains(ip));
    let peer = peer.to_canonical();
    if !is_trusted(peer) {
        return peer;
    }
    // Varios cabecalhos valem como uma lista so, na ordem em que chegaram.
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .flat_map(|value| value.to_str().unwrap_or("").split(','))
        .collect();
    let mut client = peer;
    for hop in hops.into_iter().rev() {
        // Entrada ilegivel: fica o ultimo salto confiavel ja visto.
        let Some(ip) = parse_hop(hop) else { break };
        client = ip;
        if !is_trusted(ip) {
            break;
        }
    }
    client
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn nets(items: &[&str]) -> Vec<IpNet> {
        items
            .iter()
            .map(|item| IpNet::parse(item).unwrap())
            .collect()
    }

    fn forwarded(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn cidr_valida_e_contem() {
        for invalid in [
            "",
            "abc",
            "10.0.0.0/",
            "10.0.0.0/33",
            "10.0.0.0/+8",
            "10.0.0.0/-1",
            "::1/129",
            "10.0.0.0/8/8",
            "[::1]",
            "10.0.0.0/0008",
        ] {
            assert!(IpNet::parse(invalid).is_none(), "{invalid}");
        }
        let net = IpNet::parse(" 10.1.2.3/8 ").unwrap();
        assert!(net.contains(ip("10.255.0.1")));
        assert!(net.contains(ip("::ffff:10.0.0.9")));
        assert!(!net.contains(ip("11.0.0.1")));
        assert!(!net.contains(ip("::1")));
        let single = IpNet::parse("192.168.0.10").unwrap();
        assert!(single.contains(ip("192.168.0.10")));
        assert!(!single.contains(ip("192.168.0.11")));
        let all = IpNet::parse("0.0.0.0/0").unwrap();
        assert!(all.contains(ip("8.8.8.8")) && !all.contains(ip("2001:db8::1")));
        let v6 = IpNet::parse("fd00::/8").unwrap();
        assert!(v6.contains(ip("fdab::1")) && !v6.contains(ip("fe80::1")));
        assert!(IpNet::parse("::/0").unwrap().contains(ip("2001:db8::1")));
        assert!(IpNet::parse("::1").unwrap().contains(ip("::1")));
        let mapped = IpNet::parse("::ffff:172.16.0.0/108").unwrap();
        assert!(mapped.contains(ip("172.16.5.5")) && !mapped.contains(ip("172.32.0.1")));

        let items = vec!["127.0.0.1".to_owned(), "x".to_owned(), "::1".to_owned()];
        let (valid, invalid) = parse_list(&items);
        assert_eq!(valid.len(), 2);
        assert_eq!(invalid, ["x"]);
    }

    #[test]
    fn ip_do_cliente_so_confia_no_proxy_configurado() {
        let proxy = ip("10.0.0.5");
        let trusted = nets(&["10.0.0.0/24", "::1"]);
        let headers = forwarded(&["203.0.113.9"]);
        // Sem proxy confiavel o cabecalho e ignorado.
        assert_eq!(client_ip(proxy, &headers, &[]), proxy);
        assert_eq!(
            client_ip(ip("198.51.100.1"), &headers, &trusted),
            ip("198.51.100.1")
        );
        assert_eq!(client_ip(proxy, &headers, &trusted), ip("203.0.113.9"));
        assert_eq!(client_ip(proxy, &HeaderMap::new(), &trusted), proxy);
        assert_eq!(
            client_ip(ip("::ffff:10.0.0.5"), &headers, &trusted),
            ip("203.0.113.9")
        );

        // O cliente forja entradas a esquerda; vale a mais a direita que nao e proxy.
        let spoofed = forwarded(&["1.1.1.1, 203.0.113.9, 10.0.0.7"]);
        assert_eq!(client_ip(proxy, &spoofed, &trusted), ip("203.0.113.9"));
        let split = forwarded(&["1.1.1.1", "203.0.113.9", "10.0.0.7"]);
        assert_eq!(client_ip(proxy, &split, &trusted), ip("203.0.113.9"));
        // Todos confiaveis: fica o mais a esquerda (cliente na rede interna).
        let internal = forwarded(&["10.0.0.20, 10.0.0.7"]);
        assert_eq!(client_ip(proxy, &internal, &trusted), ip("10.0.0.20"));
        // Porta (IIS/ARR) e IPv6 com colchetes.
        let ported = forwarded(&["203.0.113.9:51234"]);
        assert_eq!(client_ip(proxy, &ported, &trusted), ip("203.0.113.9"));
        let bracketed = forwarded(&["[2001:db8::7]:443"]);
        assert_eq!(
            client_ip(ip("::1"), &bracketed, &trusted),
            ip("2001:db8::7")
        );
        // Entrada ilegivel: para no ultimo salto confiavel.
        let garbage = forwarded(&["203.0.113.9, lixo, 10.0.0.7"]);
        assert_eq!(client_ip(proxy, &garbage, &trusted), ip("10.0.0.7"));
        let empty = forwarded(&["203.0.113.9,"]);
        assert_eq!(client_ip(proxy, &empty, &trusted), proxy);
    }
}
