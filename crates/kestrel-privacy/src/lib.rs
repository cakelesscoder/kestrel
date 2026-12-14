//! Kestrel privacy core (no GTK): content-blocker list downloads and ClearURLs URL cleaning.
//!
//! * [`lists::update`] / [`lists::load_cached`] — fetch & cache the WebKit content-blocker
//!   JSON lists and the ClearURLs catalogue (blocking; run off the main thread).
//! * [`ClearUrls`] — compiled ClearURLs rules; [`ClearUrls::clean`] on every navigation.

pub mod clearurls;
pub mod fetch;
pub mod lists;

pub use clearurls::ClearUrls;
pub use lists::{ListStatus, Report};
