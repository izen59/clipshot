use anyhow::bail;

/// The four capture modes exposed by the extension and the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    Region,
    Window,
    Screen,
    Monitor,
}

impl CaptureMode {
    pub const ALL: [Self; 4] = [Self::Region, Self::Window, Self::Screen, Self::Monitor];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::Window => "window",
            Self::Screen => "screen",
            Self::Monitor => "monitor",
        }
    }
}

/// S3: ask the extension for raw PNG bytes, falling back to the interactive
/// portal screenshot when the extension is unavailable.
pub async fn capture(mode: CaptureMode) -> anyhow::Result<Vec<u8>> {
    bail!(
        "capture backend not implemented yet (mode: {})",
        mode.as_str()
    )
}
