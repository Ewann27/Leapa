//! # capture-engine
//! Frame acquisition via Windows Graphics Capture (WGC) or DXGI Desktop
//! Duplication, feeding an owning-GPU `ID3D11Texture2D` pool. Zero-copy: frames
//! go straight from the capture texture to the encoder. Implemented in slices;
//! this scaffold fixes the backend abstraction and pool math that is testable now.

use core_types::{CaptureBackend, MonitorId, Resolution};

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("backend unavailable: {0}")]
    BackendUnavailable(String),
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
}

/// A raw captured frame handed to the encoder. In the real impl this wraps a
/// GPU texture handle; here it is the metadata + a pool slot index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapturedFrame {
    pub monitor: MonitorId,
    pub size: Resolution,
    pub pool_slot: u16,
    pub qpc_us: i64,
}

/// Configuration for the texture pool. A small ring of GPU textures avoids
/// per-frame allocation.
#[derive(Debug, Clone, PartialEq)]
pub struct PoolConfig {
    pub capacity: u16,
    pub size: Resolution,
}

impl PoolConfig {
    pub const DEFAULT_CAPACITY: u16 = 4;

    /// Index math for the ring pool (pure, tested now).
    pub fn next_slot(&self, current: u16) -> u16 {
        (current + 1) % self.capacity.max(1)
    }
}

/// Abstraction over WGC / DXGI so the rest of the engine is backend-agnostic.
pub trait FrameSource: Send {
    fn backend(&self) -> CaptureBackend;
    fn request_frame(&mut self) -> Result<Option<CapturedFrame>, CaptureError>;
}

/// Select the best backend for the active OS, honoring anti-cheat-safe defaults.
pub fn choose_backend(build: u32, user_override: Option<CaptureBackend>) -> CaptureBackend {
    user_override.unwrap_or_else(|| CaptureBackend::default_for_build(build))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_wraps() {
        let p = PoolConfig {
            capacity: 4,
            size: Resolution {
                width: 1920,
                height: 1080,
            },
        };
        assert_eq!(p.next_slot(3), 0);
        assert_eq!(p.next_slot(1), 2);
    }

    #[test]
    fn override_wins() {
        assert_eq!(
            choose_backend(19045, Some(CaptureBackend::Wgc)),
            CaptureBackend::Wgc
        );
        assert_eq!(choose_backend(19045, None), CaptureBackend::Dxgi);
    }
}
