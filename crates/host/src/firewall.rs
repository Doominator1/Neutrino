//! Keeps one inbound Windows Firewall rule, "Neutrino", that allows this
//! executable on its UDP port. Created at startup, or corrected if the path
//! or port changed. Without a password it lets in private and VPN
//! addresses only. Needs admin rights (the engine runs as SYSTEM).

use windows::core::BSTR;
use windows::Win32::Foundation::VARIANT_TRUE;
use windows::Win32::NetworkManagement::WindowsFirewall::{
    INetFwPolicy2, INetFwRule, NetFwPolicy2, NetFwRule, NET_FW_ACTION_ALLOW,
    NET_FW_IP_PROTOCOL_UDP, NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

const RULE: &str = "Neutrino";

/// The private IPv4 ranges, and the shared one VPNs like Tailscale use.
const PRIVATE: &str = "LocalSubnet,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,100.64.0.0/10";

/// Returns a one-line status for the log. Fails if the rule can't be made
/// (the engine must run elevated; it runs as SYSTEM).
pub fn ensure_rule(port: u16, anyone: bool) -> crate::Result<String> {
    ensure(port, anyone).map(|s| format!("firewall: {s}")).map_err(|e| {
        crate::Error(format!(
            "firewall rule for UDP {port}: {e}"
        ))
    })
}

/// Takes the rule out again.
pub fn remove_rule() -> crate::Result<()> {
    let remove = || unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        policy.Rules()?.Remove(&BSTR::from(RULE))
    };
    remove().map_err(|e: windows::core::Error| crate::Error(format!("removing the firewall rule: {e}")))
}

fn ensure(port: u16, anyone: bool) -> windows::core::Result<&'static str> {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let from = BSTR::from(if anyone { "*" } else { PRIVATE });
    let ports = BSTR::from(port.to_string());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let policy: INetFwPolicy2 = CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER)?;
        let rules = policy.Rules()?;
        if let Ok(rule) = rules.Item(&BSTR::from(RULE)) {
            rule.SetApplicationName(&BSTR::from(exe.as_str()))?;
            rule.SetLocalPorts(&ports)?;
            rule.SetRemoteAddresses(&from)?;
            return Ok("rule updated");
        }
        let rule: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
        rule.SetName(&BSTR::from(RULE))?;
        rule.SetDescription(&BSTR::from("Neutrino remote desktop stream (UDP)"))?;
        rule.SetApplicationName(&BSTR::from(exe.as_str()))?;
        rule.SetProtocol(NET_FW_IP_PROTOCOL_UDP.0)?;
        rule.SetLocalPorts(&ports)?;
        rule.SetRemoteAddresses(&from)?;
        rule.SetDirection(NET_FW_RULE_DIR_IN)?;
        rule.SetAction(NET_FW_ACTION_ALLOW)?;
        rule.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
        rule.SetEnabled(VARIANT_TRUE)?;
        rules.Add(&rule)?;
        Ok("rule added")
    }
}
