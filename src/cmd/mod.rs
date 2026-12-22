pub(crate) mod attach;
pub(crate) mod auth_accounts;
pub(crate) mod auth_broker;
pub(crate) mod chat;
pub(crate) mod daemon;
pub(crate) mod login;
pub(crate) mod memory;
pub(crate) mod prompt;
pub(crate) mod quota_keeper;
pub(crate) mod removed;
pub(crate) mod retention;
pub(crate) mod rpc;
pub(crate) mod rpc_role_context;
pub(crate) mod send;
pub(crate) mod status;
pub(crate) mod tools;
pub(crate) mod trace;

/// First 8 bytes of a session id for display, cut on a char boundary.
pub(crate) fn id_prefix(id: &str) -> &str {
    agent_core::truncate_str(id, 8)
}

#[cfg(test)]
mod tests {
    use super::id_prefix;

    #[test]
    fn id_prefix_survives_short_and_non_ascii_ids() {
        assert_eq!(id_prefix(""), "");
        assert_eq!(id_prefix("abc"), "abc");
        assert_eq!(id_prefix("0123456789"), "01234567");
        // 4 chars fill exactly 8 bytes; the fifth is dropped.
        assert_eq!(id_prefix("ééééé"), "éééé");
        // 7 ASCII + a 2-byte char straddling byte 8.
        assert_eq!(id_prefix("abcdefgé"), "abcdefg");
    }
}
