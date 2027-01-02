//! 租户私网 IPv4（`/32`）格式校验与地址池空闲主机选择规则。

use super::Failure;
use ipnet::Ipv4Net;
use std::net::Ipv4Addr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserNetwork {
    pub tenant_id: String,
    pub cidr: String,
}

/// 校验规范的私网 `/32` CIDR（如 `"10.247.0.16/32"`），返回主机序 IPv4 整数。
pub fn parse_private_host_cidr(text: &str) -> Result<u32, Failure> {
    let net = text.parse::<Ipv4Net>().map_err(|_| Failure::Invalid)?;
    if net.prefix_len() != 32 || !net.network().is_private() || net.to_string() != text {
        return Err(Failure::Invalid);
    }
    Ok(u32::from(net.network()))
}

/// 解析私网地址池子网，返回可用主机地址首尾区间 `(start, end)`。
pub fn parse_private_pool_bounds(pool: &str) -> Result<(u32, u32), Failure> {
    let net = pool.parse::<Ipv4Net>().map_err(|_| Failure::Storage)?;
    if net.addr() != net.network() || !net.network().is_private() || !net.broadcast().is_private() {
        return Err(Failure::Storage);
    }
    let mut hosts = net.hosts();
    let start = u32::from(hosts.next().ok_or(Failure::IpPoolExhausted)?);
    let end = u32::from(hosts.next_back().unwrap_or(Ipv4Addr::from(start)));
    Ok((start, end))
}

/// 从已升序排列的已占用地址列表中选出 `[start, end]` 内最小空闲地址。
pub fn select_lowest_free_host(start: u32, end: u32, used_sorted: &[u32]) -> Result<u32, Failure> {
    let mut next = start;
    for &used in used_sorted {
        if used < next {
            continue;
        }
        if used > next {
            break;
        }
        next = used.checked_add(1).ok_or(Failure::IpPoolExhausted)?;
    }
    if next > end {
        return Err(Failure::IpPoolExhausted);
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_single_private_host_cidr_and_picks_free_pool_slot() {
        for bad in ["10.247.0.3/28", "192.0.2.1/32", "::1/128", "not-an-ip"] {
            assert_eq!(parse_private_host_cidr(bad), Err(Failure::Invalid));
        }
        let ip = parse_private_host_cidr("10.247.0.16/32").unwrap();
        let (start, end) = parse_private_pool_bounds("10.247.0.16/30").unwrap();
        assert_eq!(ip + 1, start);
        assert_eq!(select_lowest_free_host(start, end, &[]).unwrap(), start);
        assert_eq!(
            select_lowest_free_host(start, end, &[start]).unwrap(),
            start + 1
        );
        assert_eq!(
            select_lowest_free_host(start, end, &[start, start + 1]),
            Err(Failure::IpPoolExhausted)
        );
    }
}
