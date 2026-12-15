//! The CDC portal protocol: cipher table, encrypted request/response, discovery.

pub mod campus;
pub mod cdc;
pub mod crypto;
pub mod discover;
pub mod keytable;
mod uplink;
pub use uplink::Uplink;

pub use campus::{
    bind_probe, campus_hosts, campus_verdict, campus_verdict_with_redirect, describe_campus_error,
    describe_pin, filter_pinned, find_campus_interface, in_campus_subnet, is_not_campus,
    missing_pinned, parse_campus_redirect, pin, probe_campus_redirect, reachable,
    try_probe_campus_redirect, CampusRedirect, IfaceInfo, Verdict, CAMPUS_PREFIX,
    DEFAULT_CHECK_URL, ERR_NOT_CAMPUS,
};
pub use cdc::{CdcClient, USER_AGENT, ZERO_ALGO_ID};
pub use crypto::{algo_family, algo_supported, algorithm_ids, decrypt_body, encrypt_body};
pub use discover::{
    discover_portal, discover_portal_with, online, online_from, online_with, probe_cdc_servers,
    NetParams,
};
