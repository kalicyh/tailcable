use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

/// Zero-trust access control policy evaluated against a connecting peer's
/// Tailnet WhoIs identity before granting a USB slot lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessPolicy {
    /// Allowed peer hostnames, node IDs, or user logins (case-insensitive).
    /// `"*"` acts as a wildcard matching any authenticated Tailnet peer.
    #[serde(default)]
    pub allow_peers: Vec<String>,

    /// Allowed Tailscale ACL tags (e.g. `"tag:flasher"` or `"flasher"`).
    #[serde(default)]
    pub allow_tags: Vec<String>,

    /// When `true` (default), only one client may hold an active lease on the slot at a time.
    #[serde(default = "default_true")]
    pub exclusive: bool,
}

impl Default for AccessPolicy {
    fn default() -> Self {
        Self {
            allow_peers: Vec::new(),
            allow_tags: Vec::new(),
            exclusive: true,
        }
    }
}

/// Structured result of evaluating an [`AccessPolicy`] against a peer identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    Allowed,
    Denied { reason: String },
}

impl PolicyDecision {
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }
}

fn normalize_tag(tag: &str) -> String {
    let trimmed = tag.trim().to_ascii_lowercase();
    trimmed.strip_prefix("tag:").unwrap_or(&trimmed).to_string()
}

impl AccessPolicy {
    /// Creates an exclusive policy that allows any authenticated peer in the same Tailnet.
    pub fn allow_all_tailnet() -> Self {
        Self::default()
    }

    /// Creates an exclusive policy restricted to specific peers (hostname, node_id, or user_login).
    pub fn for_peers<I, S>(peers: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allow_peers: peers.into_iter().map(Into::into).collect(),
            allow_tags: Vec::new(),
            exclusive: true,
        }
    }

    /// Creates an exclusive policy restricted to peers carrying any of the given ACL tags.
    pub fn for_tags<I, S>(tags: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            allow_peers: Vec::new(),
            allow_tags: tags.into_iter().map(Into::into).collect(),
            exclusive: true,
        }
    }

    /// Evaluates whether a peer with the given WhoIs attributes is permitted to access this slot.
    ///
    /// - If both `allow_peers` and `allow_tags` are empty, any authenticated Tailnet peer is allowed.
    /// - Otherwise, the peer must match at least one entry in `allow_peers` (matching `hostname`,
    ///   `node_id`, `user_login`, or `"*"`) OR carry at least one tag listed in `allow_tags`.
    pub fn evaluate(
        &self,
        hostname: &str,
        node_id: &str,
        user_login: &str,
        peer_tags: &[String],
    ) -> PolicyDecision {
        if self.allow_peers.is_empty() && self.allow_tags.is_empty() {
            return PolicyDecision::Allowed;
        }

        let peer_matched = self.allow_peers.iter().any(|allowed| {
            let candidate = allowed.trim();
            candidate == "*"
                || (!hostname.is_empty() && candidate.eq_ignore_ascii_case(hostname))
                || (!node_id.is_empty() && candidate.eq_ignore_ascii_case(node_id))
                || (!user_login.is_empty() && candidate.eq_ignore_ascii_case(user_login))
        });

        if peer_matched {
            return PolicyDecision::Allowed;
        }

        let tag_matched = self.allow_tags.iter().any(|allowed_tag| {
            let target = normalize_tag(allowed_tag);
            !target.is_empty()
                && peer_tags
                    .iter()
                    .any(|peer_tag| normalize_tag(peer_tag) == target)
        });

        if tag_matched {
            return PolicyDecision::Allowed;
        }

        PolicyDecision::Denied {
            reason: format!(
                "peer '{hostname}' (node '{node_id}', login '{user_login}') does not match allow_peers or allow_tags"
            ),
        }
    }

    /// Convenience boolean wrapper around [`Self::evaluate`].
    pub fn is_peer_allowed(
        &self,
        hostname: &str,
        node_id: &str,
        user_login: &str,
        peer_tags: &[String],
    ) -> bool {
        self.evaluate(hostname, node_id, user_login, peer_tags)
            .is_allowed()
    }

    /// Checks whether `requester` may acquire or renew a lease given the `current_holder`.
    pub fn can_acquire_lease(&self, current_holder: Option<&str>, requester: &str) -> bool {
        if !self.exclusive {
            return true;
        }
        match current_holder {
            None => true,
            Some(holder) => holder.eq_ignore_ascii_case(requester),
        }
    }
}
