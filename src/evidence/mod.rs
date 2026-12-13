pub mod api;
pub mod instrumentation;
pub mod ledger;
pub mod store;

pub(crate) fn timestamp() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .expect("UTC system time must be representable as RFC 3339")
}
