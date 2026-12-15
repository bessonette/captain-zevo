//! Machines on the user's tailnet, offered as hosts to add.
//!
//! Read from the `tailscale` command-line tool when it is installed and
//! connected. Everything here is optional: without Tailscale there is simply
//! nothing to offer.

use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::model::Host;
use crate::programs;

/// Another machine on the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// Its short name on the tailnet, such as `buildbox`.
    pub name: String,
    /// What to connect to: its MagicDNS name, or its IP address when the
    /// tailnet has MagicDNS turned off.
    pub address: String,
    /// Every name and address it answers to, for matching registered hosts.
    pub known_as: Vec<String>,
    pub os: String,
}

impl Peer {
    /// Whether a registered host is this machine.
    pub fn is(&self, host: &Host) -> bool {
        let machine = host.ssh.rsplit('@').next().unwrap_or(&host.ssh);
        self.known_as.iter().any(|known| {
            known.eq_ignore_ascii_case(machine) || known.eq_ignore_ascii_case(&host.address)
        })
    }
}

/// Where the `tailscale` tool is installed, if it is.
///
/// - macOS: the app (App Store or standalone) keeps its command inside the
///   bundle and puts nothing on the PATH. It comes first: a Homebrew
///   `tailscale` beside it cannot reach the app's tailscaled.
/// - Windows: the installer puts `tailscale.exe` in Program Files and
///   usually on the PATH; both are searched.
/// - Linux and the rest: on the PATH (`/usr/bin`, `/usr/local/bin`).
fn program() -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        let app = PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        if app.is_file() {
            return Some(app);
        }
    }
    let mut dirs = Vec::new();
    if cfg!(windows) {
        dirs.extend(
            std::env::var_os("ProgramFiles").map(|dir| PathBuf::from(dir).join("Tailscale")),
        );
    }
    programs::find("tailscale", &dirs)
}

/// The machines on the tailnet that are online and could run Docker. Empty
/// when Tailscale is not installed or not connected; an error when it is
/// installed but its answer could not be read, saying why.
pub fn peers() -> Result<Vec<Peer>, String> {
    let Some(program) = program() else {
        return Ok(Vec::new());
    };
    let output = status_command(&program)
        .output()
        .map_err(|e| format!("could not run {}: {e}", program.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.trim();
        return Err(format!(
            "{} status --json failed ({}){}{}",
            program.display(),
            output.status,
            if reason.is_empty() { "" } else { ": " },
            reason
        ));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse(&stdout).map_err(|e| {
        // What it said instead, so the message explains itself.
        let said = |text: &str| {
            let text = text.trim();
            let short: String = text.chars().take(160).collect();
            if text.is_empty() {
                "nothing".to_string()
            } else if short.len() < text.len() {
                format!("\"{short}…\"")
            } else {
                format!("\"{short}\"")
            }
        };
        format!(
            "could not read the output of {} status --json ({e}). It printed {}; its errors: {}",
            program.display(),
            said(&stdout),
            said(&String::from_utf8_lossy(&output.stderr))
        )
    })
}

/// `tailscale status --json`, set up to answer as a command wherever Zevo
/// runs. The macOS app's binary is both the app and the command, and acts as
/// the command only when it sees a terminal's `TERM` (or `TERM_PROGRAM`).
/// An app opened from Finder has neither, so without this the binary tries
/// to open its own window, prints "The Tailscale GUI failed to start" and
/// still exits 0.
fn status_command(program: &std::path::Path) -> Command {
    let mut command = Command::new(program);
    command.args(["status", "--json"]).stdin(Stdio::null());
    if std::env::var_os("TERM").is_none() {
        command.env("TERM", "xterm-256color");
    }
    command
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
struct Status {
    backend_state: String,
    current_tailnet: Option<Tailnet>,
    peer: std::collections::BTreeMap<String, Node>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Tailnet {
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns_enabled: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Node {
    #[serde(rename = "HostName")]
    host_name: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "TailscaleIPs")]
    ips: Vec<String>,
    #[serde(rename = "OS")]
    os: String,
    #[serde(rename = "Online")]
    online: bool,
}

/// Reads the output of `tailscale status --json`. Nothing to offer, but no
/// error, when Tailscale is stopped or signed out.
fn parse(json: &str) -> Result<Vec<Peer>, serde_json::Error> {
    let status = serde_json::from_str::<Status>(json)?;
    if status.backend_state != "Running" {
        return Ok(Vec::new());
    }
    let magic_dns = status.current_tailnet.is_some_and(|t| t.magic_dns_enabled);
    let mut peers: Vec<Peer> = status
        .peer
        .into_values()
        .filter(|node| node.online)
        // Phones and televisions do not run Docker.
        .filter(|node| !["ios", "android", "tvos"].contains(&node.os.to_lowercase().as_str()))
        .filter_map(|node| {
            let dns = node.dns_name.trim_end_matches('.').to_string();
            let short = dns.split('.').next().unwrap_or_default().to_string();
            let ip = node
                .ips
                .iter()
                .find(|ip| !ip.contains(':'))
                .or(node.ips.first())
                .cloned();
            let address = match (magic_dns && !dns.is_empty(), ip) {
                (true, _) => dns.clone(),
                (false, Some(ip)) => ip,
                (false, None) => return None,
            };
            let name = if short.is_empty() {
                node.host_name.clone()
            } else {
                short.clone()
            };
            let mut known_as = vec![dns, short, node.host_name];
            known_as.extend(node.ips);
            known_as.retain(|known| !known.is_empty());
            Some(Peer {
                name,
                address,
                known_as,
                os: node.os,
            })
        })
        .collect();
    peers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(magic_dns: bool, state: &str) -> String {
        format!(
            r#"{{
  "Version": "1.80.0",
  "BackendState": "{state}",
  "Self": {{"HostName": "laptop", "DNSName": "laptop.tail1234.ts.net.", "Online": true}},
  "CurrentTailnet": {{"Name": "me@example.com", "MagicDNSSuffix": "tail1234.ts.net", "MagicDNSEnabled": {magic_dns}}},
  "Peer": {{
    "nodekey:aa": {{"HostName": "Build Box", "DNSName": "buildbox.tail1234.ts.net.", "OS": "linux",
                    "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1"], "Online": true}},
    "nodekey:bb": {{"HostName": "nas", "DNSName": "nas.tail1234.ts.net.", "OS": "linux",
                    "TailscaleIPs": ["100.64.0.9"], "Online": false}},
    "nodekey:cc": {{"HostName": "iPhone", "DNSName": "iphone.tail1234.ts.net.", "OS": "iOS",
                    "TailscaleIPs": ["100.64.0.10"], "Online": true}},
    "nodekey:dd": {{"HostName": "attic", "DNSName": "attic.tail1234.ts.net.", "OS": "macOS",
                    "TailscaleIPs": ["100.64.0.11"], "Online": true}}
  }}
}}"#
        )
    }

    #[test]
    fn offers_the_online_computers_by_their_tailnet_name() {
        let peers = parse(&status(true, "Running")).unwrap();
        let names: Vec<&str> = peers.iter().map(|p| p.name.as_str()).collect();
        // Not the offline one, not the phone, not this machine.
        assert_eq!(names, ["attic", "buildbox"]);
        assert_eq!(peers[1].address, "buildbox.tail1234.ts.net");
        // The address is accepted as an SSH destination.
        assert!(Host::from_ssh(&peers[1].address, Some(&peers[1].name), None).is_ok());
    }

    #[test]
    fn uses_the_ip_address_when_the_tailnet_has_no_magic_dns() {
        let peers = parse(&status(false, "Running")).unwrap();
        assert_eq!(peers[1].address, "100.101.102.103");
    }

    #[test]
    fn offers_nothing_when_tailscale_is_stopped() {
        assert_eq!(parse(&status(true, "Stopped")).unwrap(), []);
        assert_eq!(parse(&status(true, "NeedsLogin")).unwrap(), []);
        assert_eq!(parse("{}").unwrap(), []);
    }

    #[test]
    fn runs_tailscale_with_a_terminal_type_even_from_a_finder_launched_app() {
        let command = status_command(std::path::Path::new("tailscale"));
        let set = command
            .get_envs()
            .find(|(key, _)| *key == "TERM")
            .and_then(|(_, value)| value);
        // Either passed on from the environment Zevo has, or set for it.
        assert!(set.is_some() || std::env::var_os("TERM").is_some());
    }

    #[test]
    fn says_so_when_the_answer_cannot_be_read() {
        assert!(parse("not json").is_err());
    }

    #[test]
    fn recognises_a_host_that_is_already_registered() {
        let peers = parse(&status(true, "Running")).unwrap();
        let buildbox = &peers[1];
        for ssh in [
            "dev@buildbox",
            "buildbox.tail1234.ts.net",
            "dev@100.101.102.103",
        ] {
            let host = Host::from_ssh(ssh, None, None).unwrap();
            assert!(buildbox.is(&host), "{ssh}");
        }
        // Registered under an SSH config name, routed at the tailnet address.
        let aliased = Host::from_ssh("work", None, Some("100.101.102.103")).unwrap();
        assert!(buildbox.is(&aliased));
        let other = Host::from_ssh("dev@attic", None, None).unwrap();
        assert!(!buildbox.is(&other));
    }
}
