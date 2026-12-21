//! Embeds the icon in the Windows executable.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/steamshelve.ico");
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../../assets/steamshelve.ico");
        resource.compile().expect("compile Windows resources");
    }
}
