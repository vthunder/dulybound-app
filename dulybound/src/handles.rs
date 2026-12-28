//! Handles: what a person may choose, and how it is written.

/// Local parts that are never issued as `<handle>@<handle domain>`: the
/// conventionally sensitive mailbox names (as mingo reserves them), and the
/// names of the parts of this service.
const RESERVED_HANDLES: &[&str] = &[
    "admin",
    "administrator",
    "root",
    "superuser",
    "postmaster",
    "hostmaster",
    "webmaster",
    "abuse",
    "security",
    "noreply",
    "no-reply",
    "mailer-daemon",
    "daemon",
    "dulybound",
    "manager",
    "paymaster",
    "adjudicator",
    "support",
    "help",
    "helpdesk",
    "official",
    "staff",
    "team",
    "billing",
    "payment",
    "payments",
    "payouts",
    "refund",
    "refunds",
    "escrow",
    "judge",
    "arbiter",
    "record",
    "relay",
    "witness",
    "gate",
    "browserid",
    "legal",
    "compliance",
    "trust",
    "safety",
    "system",
    "info",
    "contact",
    "account",
    "accounts",
];

/// `sys` and the whole `sys-*` namespace are reserved too (system
/// authorities on the record are named `sys-<role>`).
fn is_reserved(h: &str) -> bool {
    // Dulybound's own name in any handle reads as Dulybound speaking, however
    // it is broken up.
    let plain: String = h.chars().filter(char::is_ascii_alphanumeric).collect();
    h == "sys" || h.starts_with("sys-") || plain.contains("dulybound") || RESERVED_HANDLES.contains(&h) || RESERVED_HANDLES.contains(&plain.as_str())
}

pub const MAX_HANDLE_LEN: usize = 31;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandleError {
    Length,
    FirstCharacter,
    Character,
    Reserved(String),
}

impl HandleError {
    /// The sentence shown under the handle field.
    pub fn reason(&self) -> String {
        match self {
            HandleError::Length => format!("A handle has 1 to {MAX_HANDLE_LEN} characters."),
            HandleError::FirstCharacter => "A handle starts with a letter or a digit.".into(),
            HandleError::Character => "A handle uses only letters, digits, dots, hyphens and underscores.".into(),
            HandleError::Reserved(h) => format!("@{h} is reserved."),
        }
    }
}

/// Validate and normalise a handle as typed: trimmed, one leading `@`
/// dropped, lowercased; `[a-z0-9._-]`, 1 to 31 characters, starting with a
/// letter or digit, and not reserved. (No `+`: that separates a handle from
/// the name of one of its agents.)
pub fn normalize_handle(raw: &str) -> Result<String, HandleError> {
    let trimmed = raw.trim();
    let h = trimmed.strip_prefix('@').unwrap_or(trimmed).to_lowercase();
    if h.is_empty() || h.len() > MAX_HANDLE_LEN {
        return Err(HandleError::Length);
    }
    if !h.chars().next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err(HandleError::FirstCharacter);
    }
    if !h.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err(HandleError::Character);
    }
    if is_reserved(&h) {
        return Err(HandleError::Reserved(h));
    }
    Ok(h)
}

/// Mail providers anyone can have an address at. An address there says
/// nothing about who the person is with, so its domain is never shown next
/// to a handle.
const PERSONAL_MAIL_DOMAINS: &[&str] = &[
    "gmail.com",
    "googlemail.com",
    "outlook.com",
    "hotmail.com",
    "live.com",
    "msn.com",
    "yahoo.com",
    "ymail.com",
    "icloud.com",
    "me.com",
    "mac.com",
    "aol.com",
    "proton.me",
    "protonmail.com",
    "pm.me",
    "fastmail.com",
    "hey.com",
    "gmx.com",
    "gmx.net",
    "mail.com",
    "zoho.com",
    "yandex.com",
];

pub fn is_personal_mail_domain(domain: &str) -> bool {
    PERSONAL_MAIL_DOMAINS.contains(&domain.to_lowercase().as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_validation() {
        assert_eq!(normalize_handle("Dan").unwrap(), "dan");
        assert_eq!(normalize_handle(" dan_m.1-x ").unwrap(), "dan_m.1-x");
        assert_eq!(normalize_handle("@Lumen").unwrap(), "lumen");
        assert_eq!(normalize_handle("").unwrap_err(), HandleError::Length);
        assert_eq!(normalize_handle("@").unwrap_err(), HandleError::Length);
        assert_eq!(normalize_handle(&"x".repeat(32)).unwrap_err(), HandleError::Length);
        assert!(normalize_handle(&"x".repeat(31)).is_ok());
        assert_eq!(normalize_handle(".leadingdot").unwrap_err(), HandleError::FirstCharacter);
        assert_eq!(normalize_handle("@@twice").unwrap_err(), HandleError::FirstCharacter);
        assert_eq!(normalize_handle("has space").unwrap_err(), HandleError::Character);
        assert_eq!(normalize_handle("bad!").unwrap_err(), HandleError::Character);
        assert_eq!(normalize_handle("dan+scout").unwrap_err(), HandleError::Character);
        assert_eq!(normalize_handle("dän").unwrap_err(), HandleError::Character);
    }

    #[test]
    fn reserved_handles_are_refused() {
        for h in ["sys", "Sys", " SYS ", "admin", "root", "sys-checkpointer", "SYS-anything", "manager", "@paymaster", "Dulybound"] {
            assert!(matches!(normalize_handle(h), Err(HandleError::Reserved(_))), "{h:?}");
        }
        assert_eq!(normalize_handle("admin").unwrap_err().reason(), "@admin is reserved.");
        // A name that only contains a reserved one is fine.
        for h in ["dulybound-support", "the.duly-bound", "paymaster_dulybound", "no.reply", "billing", "system"] {
            assert!(matches!(normalize_handle(h), Err(HandleError::Reserved(_))), "{h:?}");
        }
        assert!(normalize_handle("sysadmin").is_ok());
        assert!(normalize_handle("managers").is_ok());
    }

    #[test]
    fn personal_mail_domains() {
        assert!(is_personal_mail_domain("gmail.com"));
        assert!(is_personal_mail_domain("GMail.com"));
        assert!(!is_personal_mail_domain("example.com"));
    }
}
