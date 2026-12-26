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

        // 声明原生支持 Windows 10 / Windows 11（避免系统落入旧版兼容垫片模式）
        // 同时开启 PerMonitorV2 多屏动态 DPI 自适应；Release 版额外嵌入管理员提权
        let trust_info = if profile == "release" {
            r#"
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>"#
        } else {
            ""
        };

        let manifest = format!(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">{trust_info}
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <!-- Windows 10 & Windows 11 -->
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}" />
    </application>
  </compatibility>
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
</assembly>
"#
        );
        res.set_manifest(&manifest);

        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile failed: {}", e);
        }
    }
}
