//! Bonjour: advertises `_beam._tcp` with TXT `enc=1`, under the computer's name, so Beam
//! lists this PC like a Mac. Also finds Tailscale addresses (100.64.0.0/10) for remote use.

use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::net::{IpAddr, Ipv4Addr};

/// The PC's "Device name" as Windows Settings shows it (System, About), with its own
/// capitals, e.g. "Kevins-Gaming-PC". COMPUTERNAME is the old all-caps form of it.
pub fn computer_name() -> String {
    use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsHostname, GetComputerNameExW};
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = unsafe { GetComputerNameExW(ComputerNamePhysicalDnsHostname, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len) };
    if ok.is_ok() && len > 0 {
        return String::from_utf16_lossy(&buf[..len as usize]);
    }
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into())
}

fn is_tailscale(ip: &Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..128).contains(&o[1])
}

pub fn local_ipv4() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => Some(v4),
            _ => None,
        })
        .collect()
}

pub fn tailscale_addresses() -> Vec<String> {
    local_ipv4().iter().filter(|ip| is_tailscale(ip)).map(|ip| ip.to_string()).collect()
}

/// Keep the returned daemon alive for as long as Beacon should be visible.
pub fn advertise(port: u16) -> Option<ServiceDaemon> {
    let name = computer_name();
    let ips: Vec<IpAddr> = local_ipv4().into_iter().filter(|ip| !is_tailscale(ip)).map(IpAddr::V4).collect();
    if ips.is_empty() {
        log::warn!("no LAN address to advertise on");
    }
    let daemon = ServiceDaemon::new().ok()?;
    let host = format!("{}.local.", name.to_lowercase());
    let info = ServiceInfo::new("_beam._tcp.local.", &name, &host, &ips[..], port, &[("enc", "1")][..]).ok()?;
    if let Err(e) = daemon.register(info) {
        log::error!("Bonjour registration failed: {e}");
        return None;
    }
    log::info!("advertising {name} on {ips:?} port {port}");
    Some(daemon)
}
