//! Whether this PC's Beacon viewer streams without the free-tier limit (BEACON-VIEWER.md):
//! Beam Unlimited or a running Beam Anywhere, bought on the web or linked from a paired
//! device, as the Beam Anywhere server last said (purchases.rs, cached for offline use).

/// True when the viewer has no daily limit.
pub fn is_unlocked() -> bool {
    crate::purchases::unlocked()
}
