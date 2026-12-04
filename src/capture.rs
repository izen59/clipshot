use std::time::Duration;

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

    fn d_bus_method(self) -> &'static str {
        match self {
            Self::Region => "CaptureRegion",
            Self::Window => "CaptureWindow",
            Self::Screen => "CaptureScreen",
            Self::Monitor => "CaptureMonitor",
        }
    }
}

/// Ask the extension for raw PNG bytes. The 180 s timeout covers an unhurried
/// interactive region selection; ordinary captures return in milliseconds.
pub async fn capture(mode: CaptureMode) -> anyhow::Result<Vec<u8>> {
    let connection = zbus::connection::Builder::session()?
        .method_timeout(Duration::from_secs(180))
        .build()
        .await?;

    let proxy = zbus::Proxy::new(
        &connection,
        crate::EXT_SERVICE,
        crate::EXT_PATH,
        crate::EXT_IFACE,
    )
    .await?;

    let bytes: Vec<u8> = proxy.call(mode.d_bus_method(), &()).await?;
    if bytes.is_empty() {
        bail!("capture cancelled or empty");
    }

    Ok(bytes)
}
