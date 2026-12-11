//! The operator's controls on providers and receivers (security F02).
//!
//! The providers of an install (its SMTP account, its WhatsApp Business
//! account, its bots) send to receivers that the organizations choose. Three
//! settings limit this:
//!
//! - `allowed_providers`: the providers that organizations can use. With no
//!   setting, each configured provider.
//! - `allowed_email_domains`: the domains of email receivers. Only the domain
//!   itself matches, not its subdomains (`example.com` does not allow
//!   `ops.example.com`). Empty: each domain.
//! - `signup = "open"`: an email or WhatsApp receiver gets alerts only after
//!   it confirms (`confirmations`). Telegram and Slack receivers need no
//!   confirmation: a Telegram bot can only write to a chat that added it, and
//!   a Slack app only to its own workspace.
//!
//! The webapp applies the rules when a person creates, changes or tests a
//! channel. The dispatcher applies them again before each send, so that a
//! channel that was made before a setting changed sends nothing that the
//! settings do not allow.

use crate::config::{Config, Signup};

/// The providers whose receivers must confirm with `signup = "open"`.
pub const CONFIRMED_PROVIDERS: &[&str] = &["email", "whatsapp"];

/// The delivery error for a provider that the install does not allow.
pub const PROVIDER_NOT_ALLOWED: &str = "the provider is not allowed on this install";

/// The delivery error for an email domain that the install does not allow.
pub const DOMAIN_NOT_ALLOWED: &str = "the email domain is not allowed on this install";

/// The delivery error for a receiver that did not confirm.
pub const NOT_CONFIRMED: &str = "the receiver is not confirmed";

/// The rules of an install for providers and receivers. The default allows
/// each provider and each receiver, with no confirmation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiverPolicy {
    /// `None`: each configured provider.
    allowed_providers: Option<Vec<String>>,
    /// Lowercase ASCII domains. Empty: each domain.
    allowed_email_domains: Vec<String>,
    /// True with `signup = "open"`.
    confirm: bool,
}

impl ReceiverPolicy {
    /// The rules of the settings of an install.
    pub fn from_config(config: &Config) -> ReceiverPolicy {
        ReceiverPolicy {
            allowed_providers: config.allowed_providers.clone(),
            allowed_email_domains: config.allowed_email_domains.clone(),
            confirm: config.signup == Signup::Open,
        }
    }

    /// True when receivers of the providers in `CONFIRMED_PROVIDERS` must
    /// confirm.
    pub fn confirms(&self) -> bool {
        self.confirm
    }

    /// True when organizations can use the provider. (The provider must also
    /// be configured.)
    pub fn allows_provider(&self, kind: &str) -> bool {
        self.allowed_providers
            .as_ref()
            .is_none_or(|allowed| allowed.iter().any(|name| name == kind))
    }

    /// True when the install allows the receiver (in its normal form): an
    /// email address must have an allowed domain. Other receivers have no
    /// rule.
    pub fn allows_receiver(&self, kind: &str, receiver: &str) -> bool {
        if kind != "email" || self.allowed_email_domains.is_empty() {
            return true;
        }
        let Some((_, domain)) = receiver.trim().rsplit_once('@') else {
            return false;
        };
        let domain = domain.to_ascii_lowercase();
        self.allowed_email_domains.contains(&domain)
    }

    /// The allowed email domains, for a message. Empty: each domain.
    pub fn allowed_email_domains(&self) -> &[String] {
        &self.allowed_email_domains
    }

    /// True when a receiver of the provider must confirm before it gets
    /// alerts.
    pub fn needs_confirmation(&self, kind: &str) -> bool {
        self.confirm && CONFIRMED_PROVIDERS.contains(&kind)
    }

    /// Why a delivery cannot go to a receiver, or `None` when it can. The
    /// reason goes into the delivery row: it has no receiver.
    pub fn refusal(&self, kind: &str, receiver: &str, confirmed: bool) -> Option<&'static str> {
        if !self.allows_provider(kind) {
            Some(PROVIDER_NOT_ALLOWED)
        } else if !self.allows_receiver(kind, receiver) {
            Some(DOMAIN_NOT_ALLOWED)
        } else if self.needs_confirmation(kind) && !confirmed {
            Some(NOT_CONFIRMED)
        } else {
            None
        }
    }
}

/// The key that finds two receivers that are the same, as in the delivery
/// insert of `alerts::write_alert`: email addresses in lowercase, other
/// receivers as they are, with no spaces at the ends. The confirmations use
/// this key too.
pub fn routing_key(provider: &str, receiver: &str) -> String {
    let receiver = receiver.trim();
    if provider == "email" {
        receiver.to_lowercase()
    } else {
        receiver.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(providers: Option<&[&str]>, domains: &[&str], confirm: bool) -> ReceiverPolicy {
        ReceiverPolicy {
            allowed_providers: providers.map(|list| list.iter().map(|s| s.to_string()).collect()),
            allowed_email_domains: domains.iter().map(|s| s.to_string()).collect(),
            confirm,
        }
    }

    #[test]
    fn the_default_allows_everything() {
        let open = ReceiverPolicy::default();
        assert!(open.allows_provider("whatsapp"));
        assert!(open.allows_receiver("email", "ops@anything.example"));
        assert!(!open.needs_confirmation("email"));
        assert_eq!(open.refusal("email", "ops@x.example", false), None);
    }

    #[test]
    fn providers_and_domains() {
        let rules = policy(Some(&["telegram", "email"]), &["example.com"], false);
        assert!(rules.allows_provider("email"));
        assert!(!rules.allows_provider("whatsapp"));
        assert!(rules.allows_receiver("email", "Ops@example.com"));
        assert!(rules.allows_receiver("email", "ops@EXAMPLE.com"));
        // A subdomain does not match.
        assert!(!rules.allows_receiver("email", "ops@mail.example.com"));
        assert!(!rules.allows_receiver("email", "ops@example.com.evil.example"));
        assert!(!rules.allows_receiver("email", "no-domain"));
        // Other providers have no domain rule.
        assert!(rules.allows_receiver("telegram", "@ops"));
        assert_eq!(
            rules.refusal("whatsapp", "+5511912345678", true),
            Some(PROVIDER_NOT_ALLOWED)
        );
        assert_eq!(
            rules.refusal("email", "ops@other.example", true),
            Some(DOMAIN_NOT_ALLOWED)
        );
        assert_eq!(rules.refusal("email", "ops@example.com", false), None);
    }

    #[test]
    fn open_sign_up_confirms_email_and_whatsapp_only() {
        let rules = policy(None, &[], true);
        assert!(rules.needs_confirmation("email"));
        assert!(rules.needs_confirmation("whatsapp"));
        assert!(!rules.needs_confirmation("telegram"));
        assert!(!rules.needs_confirmation("slack"));
        assert_eq!(
            rules.refusal("email", "ops@example.com", false),
            Some(NOT_CONFIRMED)
        );
        assert_eq!(rules.refusal("email", "ops@example.com", true), None);
        assert_eq!(rules.refusal("telegram", "@ops", false), None);
    }

    #[test]
    fn routing_keys() {
        assert_eq!(routing_key("email", " Ops@Example.com "), "ops@example.com");
        assert_eq!(routing_key("telegram", " @Ops "), "@Ops");
    }
}
