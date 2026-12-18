use std::net::{
  IpAddr,
  Ipv4Addr,
  Ipv6Addr,
};

use hmac::{
  Hmac,
  Mac,
};
use sha2::Sha256;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

/// Вычислить заголовок подписи `X-MemBank-Signature`: `v1=<hex(HMAC_SHA256(secret, "{ts}.{body}"))>`.
pub fn sign_webhook_payload(secret: &str, timestamp: i64, raw_body: &[u8]) -> String
{
  let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
  mac.update(timestamp.to_string().as_bytes());
  mac.update(b".");
  mac.update(raw_body);
  let tag = mac.finalize().into_bytes();
  format!("v1={}", hex::encode(tag))
}

/// Проверить подпись вебхука в постоянном времени (`constant-time`).
#[cfg(test)]
pub fn verify_webhook_signature(secret: &str,
                                timestamp: i64,
                                raw_body: &[u8],
                                signature_header: &str)
                                -> bool
{
  let Some(hex_sig) = signature_header.strip_prefix("v1=")
  else
  {
    return false;
  };
  let Ok(expected_bytes) = hex::decode(hex_sig)
  else
  {
    return false;
  };

  let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
  mac.update(timestamp.to_string().as_bytes());
  mac.update(b".");
  mac.update(raw_body);
  mac.verify_slice(&expected_bytes).is_ok()
}

/// Защита от SSRF: блокирует все loopback, private, link-local, CGNAT, multicast и IPv4-mapped адреса.
pub fn is_forbidden_ip(ip: IpAddr) -> bool
{
  match ip
  {
    IpAddr::V4(v4) => is_forbidden_ipv4(v4),
    IpAddr::V6(v6) => is_forbidden_ipv6(v6),
  }
}

fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool
{
  let octets = ip.octets();
  let is_cgnat = octets[0] == 100 && (64..=127).contains(&octets[1]);
  ip.is_loopback()
  || ip.is_private()
  || ip.is_link_local()
  || ip.is_unspecified()
  || ip.is_broadcast()
  || ip.is_multicast()
  || ip.is_documentation()
  || is_cgnat
}

fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool
{
  if let Some(mapped_v4) = ip.to_ipv4_mapped()
  {
    return is_forbidden_ipv4(mapped_v4);
  }
  let seg0 = ip.segments()[0];
  let is_unique_local = (seg0 & 0xfe00) == 0xfc00; // fc00::/7
  let is_link_local = (seg0 & 0xffc0) == 0xfe80; // fe80::/10

  ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() || is_unique_local || is_link_local
}

/// Проверить схему и хост `webhook_url` (в проде разрешён строго `https://`).
pub fn validate_webhook_url(raw_url: &str, allow_http_dev: bool) -> Result<Url, String>
{
  let parsed = Url::parse(raw_url).map_err(|e| format!("invalid webhook url: {e}"))?;
  match parsed.scheme()
  {
    "https" =>
    {}
    "http" if allow_http_dev =>
    {}
    other => return Err(format!("disallowed webhook scheme: {other}")),
  }
  if parsed.host_str().is_none()
  {
    return Err("webhook url must include a host".to_string());
  }
  Ok(parsed)
}

/// Разрешить DNS-имя `webhook_url` и убедиться, что ни один IP-адрес не попадает в запрещённые диапазоны (SSRF).
pub async fn resolve_and_check_ssrf(url: &Url) -> Result<(), String>
{
  let host = url.host_str().ok_or("missing host")?;
  let port = url.port_or_known_default().unwrap_or(443);

  let addrs = tokio::net::lookup_host((host, port))
    .await
    .map_err(|e| format!("DNS resolution failed for {host}: {e}"))?;

  let mut count = 0usize;
  for addr in addrs
  {
    count += 1;
    if is_forbidden_ip(addr.ip())
    {
      return Err(format!("SSRF blocked: resolved forbidden IP {}", addr.ip()));
    }
  }
  if count == 0
  {
    return Err(format!("no IP addresses resolved for {host}"));
  }
  Ok(())
}

/// Экспоненциальный backoff ретраев вебхуков: `10s -> 60s -> 300s -> 1800s -> 7200s`.
pub fn exponential_backoff_seconds(attempt: i32) -> i64
{
  match attempt
  {
    ..=1 => 10,
    2 => 60,
    3 => 300,
    4 => 1800,
    _ => 7200,
  }
}

#[cfg(test)]
mod tests
{
  use super::*;

  #[test]
  fn hmac_signature_signs_and_verifies_strictly()
  {
    let secret = "whsec_super_secret";
    let ts = 1_734_530_000;
    let body = br#"{"event_id":"abc","type":"payment.succeeded"}"#;

    let sig = sign_webhook_payload(secret, ts, body);
    assert!(sig.starts_with("v1="));
    assert!(verify_webhook_signature(secret, ts, body, &sig));
    assert!(!verify_webhook_signature("wrong_secret", ts, body, &sig));
    assert!(!verify_webhook_signature(secret, ts + 1, body, &sig));
    assert!(!verify_webhook_signature(secret, ts, b"{}", &sig));
  }

  #[test]
  fn ssrf_guard_blocks_internal_ranges_and_allows_public_ips()
  {
    for blocked in ["127.0.0.1",
                    "10.0.0.1",
                    "172.16.0.5",
                    "192.168.1.10",
                    "169.254.169.254",
                    "100.64.0.1",
                    "::1",
                    "fc00::1",
                    "fe80::1",
                    "::ffff:127.0.0.1"]
    {
      let ip: IpAddr = blocked.parse().unwrap();
      assert!(is_forbidden_ip(ip), "expected {blocked} to be blocked");
    }

    for allowed in ["1.1.1.1",
                    "8.8.8.8",
                    "93.184.216.34",
                    "2606:4700:4700::1111"]
    {
      let ip: IpAddr = allowed.parse().unwrap();
      assert!(!is_forbidden_ip(ip), "expected {allowed} to be allowed");
    }

    assert!(validate_webhook_url("http://example.com/hook", false).is_err());
    assert!(validate_webhook_url("https://example.com/hook", false).is_ok());
  }

  #[test]
  fn exponential_backoff_schedule_matches_spec()
  {
    assert_eq!(exponential_backoff_seconds(1), 10);
    assert_eq!(exponential_backoff_seconds(2), 60);
    assert_eq!(exponential_backoff_seconds(3), 300);
    assert_eq!(exponential_backoff_seconds(4), 1800);
    assert_eq!(exponential_backoff_seconds(5), 7200);
  }
}
