// Windows: put the icon into hematite.exe for Explorer, the taskbar and the Start menu.
fn main() {
    println!("cargo:rerun-if-changed=assets/hematite.ico");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/hematite.ico");
        res.compile().expect("compiling the Windows resources");
    }
}
