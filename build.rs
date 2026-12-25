fn main() {
    println!("cargo:rerun-if-changed=assets/panda.ico");
    println!("cargo:rerun-if-changed=assets/panda_64.rgba");
    println!("cargo:rerun-if-changed=assets/panda_128.rgba");

    #[cfg(target_os = "windows")]
    {
        let profile = std::env::var("PROFILE").unwrap_or_default();
        let mut res = winresource::WindowsResource::new();

        if std::path::Path::new("assets/panda.ico").exists() {
            res.set_icon("assets/panda.ico");
        }

        // Release 构建自动嵌入管理员提权 Manifest，启动时只弹一次 UAC
        if profile == "release" {
            res.set_manifest(
                r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
            );
        }

        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile failed: {}", e);
        }
    }
}
