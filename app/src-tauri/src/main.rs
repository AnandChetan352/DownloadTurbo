#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Hidden CLI modes invoked by the installer custom actions.
    if args.iter().any(|a| a == "--uninstall-hook") {
        turbo_dl_app_lib::integration::uninstall_cleanup();
        return;
    }
    if args.iter().any(|a| a == "--install-policies") {
        turbo_dl_app_lib::integration::run_install_policies();
        return;
    }
    turbo_dl_app_lib::run()
}
