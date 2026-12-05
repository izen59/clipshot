pub mod capture;
pub mod db;
pub mod dbus;
pub mod image_edit;
pub mod infer;
pub mod mmproj;
pub mod ocr;
pub mod paths;
pub mod search;
pub mod secrets;
pub mod settings;
pub mod vlm;

pub const APP_ID: &str = "org.clipshot.App";
pub const APP_PATH: &str = "/org/clipshot/App";
pub const APP_IFACE: &str = "org.clipshot.App";

pub const EXT_SERVICE: &str = "org.clipshot.Shell";
pub const EXT_PATH: &str = "/org/clipshot/Shell";
pub const EXT_IFACE: &str = "org.clipshot.Shell";
pub const EXT_UUID: &str = "clipshot@izen.local";
