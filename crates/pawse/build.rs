fn main() {
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../ui_resources/assets/app-icon/icon.ico");
        res.set_icon_with_id("../ui_resources/assets/app-icon/winter/icon.ico", "2");
        res.compile().expect("failed to embed Windows resources");
    }
}
