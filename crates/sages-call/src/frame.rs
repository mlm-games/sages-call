//! The pixel handoff between the media engine and the renderer.
//!
//! The engine is already latest-frame-wins: a slow consumer drops frames
//! rather than lagging. So [`FrameSlot`] is not a rate limiter and must not be
//! used as one — double-dropping there is how you get a stream that looks
//! frozen when it is merely busy. It exists so the renderer can find pixels by
//! [`TileId`] without touching engine types, and skip the texture upload when
//! the generation has not moved.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::state::TileId;

/// Chroma layout. Remote MatrixRTC video is always I420; NV12 exists so a host
/// can hand hardware-decoder output straight through without a CPU conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// 3 planes: Y at full resolution, then U and V at half.
    I420,
    /// 2 planes: Y at full resolution, then interleaved UV at half.
    Nv12,
}

impl PixelFormat {
    pub fn chroma_width(width: u32) -> u32 {
        width.div_ceil(2)
    }

    /// Chroma plane height. `height / 2` truncates and misaligns every odd-sized
    /// stream; `div_ceil` is what the engine's own buffers use.
    pub fn chroma_height(height: u32) -> u32 {
        height.div_ceil(2)
    }
}

#[derive(Clone)]
pub struct Plane {
    pub data: Arc<[u8]>,
    /// Bytes per row. May exceed `width`, so it is not derivable from the
    /// width and must be carried with the plane.
    pub stride: u32,
}

impl Plane {
    pub fn new(data: impl Into<Arc<[u8]>>, stride: u32) -> Self {
        Self {
            data: data.into(),
            stride,
        }
    }

    /// Bytes actually backing one row, clamped to the buffer. A `Vec` from a
    /// decoder is often longer than `stride * height`; there is no reason to
    /// upload the slack.
    pub fn row_bytes(&self) -> usize {
        self.data.len().min(self.stride as usize)
    }
}

#[derive(Clone)]
pub struct VideoFrame {
    pub format: PixelFormat,
    pub width: u32,
    pub height: u32,
    /// I420: `[Y, U, V]`. NV12: `[Y, UV]`.
    pub planes: Vec<Plane>,
    /// Capture timestamp in microseconds, as reported by the transport. May be
    /// on a different clock than ours, so never subtract it from a local
    /// `Instant` — use [`VideoFrame::local_age`].
    pub timestamp_us: i64,
    /// Rotation the sender applied. The renderer applies it; do not bake it into
    /// the planes.
    pub rotation: Rotation,
    /// When this frame arrived locally. This, not `timestamp_us`, is what
    /// staleness means for us.
    pub received_at: Instant,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    /// Whether the frame is stored portrait while the sender meant landscape.
    /// The renderer must rotate; a shader that ignores this shows side-lying
    /// video.
    pub fn is_transposed(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    pub fn degrees(self) -> u16 {
        match self {
            Self::Deg0 => 0,
            Self::Deg90 => 90,
            Self::Deg180 => 180,
            Self::Deg270 => 270,
        }
    }
}

impl VideoFrame {
    pub fn plane(&self, index: usize) -> Option<&Plane> {
        self.planes.get(index)
    }

    /// How long ago this frame arrived. Measured against a local clock because
    /// `timestamp_us` is the transport's, not ours.
    pub fn local_age(&self) -> std::time::Duration {
        self.received_at.elapsed()
    }

    /// Whether the planes match the declared format and dimensions. Cheap, and
    /// it catches a stride/dimension mismatch before it becomes a garbled tile.
    pub fn validate(&self) -> Result<(), FrameError> {
        let expected = match self.format {
            PixelFormat::I420 => 3,
            PixelFormat::Nv12 => 2,
        };
        if self.planes.len() != expected {
            return Err(FrameError::PlaneCount {
                expected,
                got: self.planes.len(),
            });
        }
        if self.width == 0 || self.height == 0 {
            return Err(FrameError::ZeroSized);
        }
        let cw = PixelFormat::chroma_width(self.width);
        let ch = PixelFormat::chroma_height(self.height);
        // (plane index, width, height) per plane. NV12 has no third plane; the
        // sentinel width 0 is skipped below, and `planes.len()` was already
        // checked against the format.
        let planes_needed: [(usize, u32, u32); 3] = match self.format {
            PixelFormat::I420 => [(0, self.width, self.height), (1, cw, ch), (2, cw, ch)],
            PixelFormat::Nv12 => [(0, self.width, self.height), (1, cw * 2, ch), (2, 0, 0)],
        };
        for (index, (_, w, h)) in planes_needed.iter().enumerate() {
            let Some(plane) = self.planes.get(index) else {
                continue;
            };
            let (w, h) = (*w, *h);
            if w == 0 {
                continue;
            }
            let need = plane.stride as usize * h as usize;
            if plane.data.len() < need {
                return Err(FrameError::PlaneTooShort {
                    needed: need,
                    got: plane.data.len(),
                });
            }
            if plane.stride < w {
                return Err(FrameError::StrideTooNarrow {
                    stride: plane.stride,
                    width: w,
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("expected {expected} planes, got {got}")]
    PlaneCount { expected: usize, got: usize },
    #[error("frame has a zero dimension")]
    ZeroSized,
    #[error("plane holds {got} bytes, needs {needed}")]
    PlaneTooShort { needed: usize, got: usize },
    #[error("plane stride {stride} is narrower than its width {width}")]
    StrideTooNarrow { stride: u32, width: u32 },
}

#[derive(Default)]
struct SlotInner {
    frame: Option<Arc<VideoFrame>>,
    generation: u64,
    /// Local receipt time of the newest frame, kept separately so a cleared slot
    /// still reports when media stopped.
    last_received: Option<Instant>,
}

/// Pixels for one tile. The engine publishes on its own task; the renderer
/// polls once per frame and never blocks either side.
#[derive(Clone, Default)]
pub struct FrameSlot {
    inner: Arc<Mutex<SlotInner>>,
}

impl FrameSlot {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn for_tile(tile: &TileId) -> Self {
        let _ = tile;
        Self::new()
    }

    /// Media side. Overwrites whatever was there; the older frame is dropped.
    pub fn publish(&self, frame: VideoFrame) {
        let mut guard = self.lock();
        guard.last_received = Some(frame.received_at);
        guard.frame = Some(Arc::new(frame));
        guard.generation = guard.generation.wrapping_add(1);
    }

    /// Render side. The generation lets the caller skip the texture upload
    /// entirely when nothing changed — the difference between a still tile and
    /// one re-uploading 30 times a second for nothing.
    pub fn latest(&self) -> Option<(Arc<VideoFrame>, u64)> {
        let guard = self.lock();
        guard.frame.clone().map(|f| (f, guard.generation))
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Identity of this slot, so a reused tile id is not mistaken for the old
    /// slot's cached frame.
    pub fn identity(&self) -> usize {
        Arc::as_ptr(&self.inner) as *const () as usize
    }

    /// How long since anything was published. `None` before the first frame.
    ///
    /// This is the detector for the most common MatrixRTC failure there is: the
    /// call is connected, the roster looks right, and no pixels ever arrive.
    pub fn last_frame_age(&self) -> Option<std::time::Duration> {
        self.lock().last_received.map(|t| t.elapsed())
    }

    /// True when the stream is up but nothing has arrived for `threshold`. A
    /// paused or off-screen tile is expected to be stale, so callers should
    /// only ask about visible tiles.
    pub fn is_stale(&self, threshold: std::time::Duration) -> bool {
        match self.last_frame_age() {
            Some(age) => age > threshold,
            // Never published at all is also stale: the tile exists, so the
            // engine promised a stream, and it never arrived.
            None => true,
        }
    }

    pub fn clear(&self) {
        let mut guard = self.lock();
        guard.frame = None;
        guard.generation = guard.generation.wrapping_add(1);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SlotInner> {
        // A poisoned slot would mean a producer panicked mid-publish. The frame
        // data is still valid and losing the whole call over it helps nobody.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl std::fmt::Debug for FrameSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.lock();
        f.debug_struct("FrameSlot")
            .field("generation", &guard.generation)
            .field("has_frame", &guard.frame.is_some())
            .finish()
    }
}

/// Pixels for one tile, resolved once so a renderer does not re-derive it
/// every frame.
#[derive(Clone, Debug)]
pub struct TileVideo {
    pub id: TileId,
    pub slot: FrameSlot,
}
