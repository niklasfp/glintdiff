//! Which repository of which host a pull request is of, and where a write to it would go. A
//! number says neither: every repository has a #7.

use std::fmt;

use super::PullRequestInfo;
use super::github::GitHubRepoRef;
use crate::pull_request::PullRequestRef;

/// A repository at its host, as an address names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryAddress {
    host: String,
    /// The port of the web address or the API, when it is written there. Never that of an SSH
    /// remote, which is another server.
    port: Option<String>,
    owner: String,
    repo: String,
}

impl RepositoryAddress {
    /// Whether both name one repository. A port counts only where both say one: a server is
    /// written with it in one place (`[github] host`) and without it in another (an SSH remote,
    /// the addresses the server itself gives out), but two that differ are two servers.
    pub fn is_same(&self, other: &Self) -> bool {
        let name = |a: &Self| format!("{}/{}/{}", a.host, a.owner, a.repo).to_lowercase();
        let two_servers = match (&self.port, &other.port) {
            (Some(own), Some(other)) => own != other,
            _ => false,
        };
        name(self) == name(other) && !two_servers
    }

    pub(crate) fn host(&self) -> &str {
        &self.host
    }

    /// The repository as a reader names it: `owner/repo` on github.com, and with its host
    /// anywhere else, so that two different ones never read the same.
    pub fn short_name(&self) -> String {
        if self.host.eq_ignore_ascii_case("github.com") && self.port.is_none() {
            format!("{}/{}", self.owner, self.repo)
        } else {
            self.to_string()
        }
    }

    /// The repository `pull_request` is of, by its address. `None` when that does not say.
    pub fn of(pull_request: &PullRequestInfo) -> Option<Self> {
        let repo = pull_request.url.parse::<PullRequestRef>().ok()?.repo?;
        Some(Self {
            host: repo.host?,
            port: web_port(&pull_request.url),
            owner: repo.owner,
            repo: repo.repo,
        })
    }

    /// Where requests for `asked` go, which was made from the remote at `remote_url`.
    pub(crate) fn asked(asked: &GitHubRepoRef, remote_url: &str) -> Self {
        let (host, port) = split_port(&asked.host);
        // GitHub's SSH server for networks that let only the port of HTTPS through.
        let host = match host {
            "ssh.github.com" => "github.com",
            host => host,
        };
        // The host that is asked is the one of the remote, or the one that is set in its place.
        // The remote's own port says which server is meant only when they are the same.
        let remote_host = authority(remote_url).map(|a| split_port(a).0);
        let of_remote = remote_host.is_some_and(|remote| remote.eq_ignore_ascii_case(host));
        Self {
            host: host.to_string(),
            port: port
                .map(str::to_string)
                .or_else(|| web_port(remote_url).filter(|_| of_remote)),
            owner: asked.owner.clone(),
            repo: asked.repo.clone(),
        }
    }
}

impl fmt::Display for RepositoryAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.host)?;
        if let Some(port) = &self.port {
            write!(f, ":{port}")?;
        }
        write!(f, "/{}/{}", self.owner, self.repo)
    }
}

/// The host requests for `sent_to` go to when only the SSH remote at `remote_url` names it, and
/// neither `[github] host` nor a web address does.
pub(crate) fn host_of_ssh_only<'a>(
    sent_to: &'a RepositoryAddress,
    remote_url: &str,
    setting: Option<&str>,
) -> Option<&'a str> {
    let set = setting.is_some_and(|host| !host.trim().is_empty());
    (!set && authority(remote_url).is_none()).then(|| sent_to.host())
}

/// `host` or `host:port` without a user, of an `http(s)` address.
fn authority(url: &str) -> Option<&str> {
    let (scheme, rest) = url.trim().split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    Some(authority.rsplit('@').next().unwrap_or(authority))
}

fn web_port(url: &str) -> Option<String> {
    split_port(authority(url)?).1.map(str::to_string)
}

fn split_port(authority: &str) -> (&str, Option<&str>) {
    match authority.split_once(':') {
        Some((host, port)) => (host, Some(port).filter(|port| !port.is_empty())),
        None => (authority, None),
    }
}
