//! Read-only operator replay of the same evidence verifier used by the helper.
//! No extraction, service changes, credentials, or backup contents are emitted.
fn main() {
    let evidence = rast::host_storage::recovery_evidence::verify_configured();
    println!(
        "{}",
        serde_json::to_string(&evidence).expect("serialize verdict")
    );
    if !(evidence.backup_verified && evidence.rollback_available) {
        std::process::exit(1);
    }
}
