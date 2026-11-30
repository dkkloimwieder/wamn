pub(super) fn recovery(status: &str) -> Option<Recovery> {
    match status {
        "pending-install" => Some(Recovery::Uninstall),
        "pending-upgrade" | "pending-rollback" => Some(Recovery::Rollback),
        _ => None,
    }
}

/// What clears an operation that a stopped writer left pending.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Recovery {
    /// A first install never finished.
    Uninstall,
    /// An upgrade or rollback never finished. Let Helm select the previous revision.
    Rollback,
}
