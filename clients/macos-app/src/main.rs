fn main() {
    #[cfg(target_os = "macos")]
    freefall_mac_app::mac::run();
    #[cfg(not(target_os = "macos"))]
    {
        eprintln!("freefall-app is the macOS menu-bar app; it runs on macOS only");
        std::process::exit(2);
    }
}
