//! Whether this PC's Beacon viewer streams without the free-tier limit (BEACON-VIEWER.md).
//! Phase 3 fills this in from Beam Unlimited, Beam Anywhere or a web licence linked to a
//! paired device; until then every viewer is on the free tier.

/// True when the viewer has no daily limit.
pub fn is_unlocked() -> bool {
    false
}
