// Some dependencies (image, ort, reqwest, thiserror) are staged for S3/S4.
#![allow(unused_crate_dependencies)]

// Keep cargo's unused-dependency lint quiet until the staged modules use them.
#[allow(unused_imports)]
use {image as _, ort as _, reqwest as _, thiserror as _};

pub mod capture;
pub mod db;
pub mod dbus;
pub mod infer;
pub mod mmproj;
pub mod ocr;
pub mod paths;
pub mod search;
pub mod secrets;
pub mod settings;

pub const APP_ID: &str = "org.clipshot.App";
pub const APP_PATH: &str = "/org/clipshot/App";
pub const APP_IFACE: &str = "org.clipshot.App";

pub const EXT_SERVICE: &str = "org.clipshot.Shell";
pub const EXT_PATH: &str = "/org/clipshot/Shell";
pub const EXT_IFACE: &str = "org.clipshot.Shell";
pub const EXT_UUID: &str = "clipshot@izen.local";
