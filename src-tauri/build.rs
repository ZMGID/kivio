#[path = "build_support/resources.rs"]
mod resources;

fn main() {
    use tauri_utils::{
        config::{parse::read_from, BundleResources, Config, WebviewInstallMode},
        platform::Target,
        resources::resource_relpath,
    };

    // Use the same platform config and CLI overlay as tauri-build.
    let target = Target::from_triple(&std::env::var("TARGET").expect("Cargo target"));
    let (mut config, _) = read_from(target, std::path::Path::new(".")).expect("Tauri config");
    if let Ok(overlay) = std::env::var("TAURI_CONFIG") {
        let overlay = serde_json::from_str(&overlay).expect("valid Tauri config overlay");
        json_patch::merge(&mut config, &overlay);
    }
    let config: Config = serde_json::from_value(config).expect("valid Tauri config");
    let identifier = config.identifier.as_str();
    assert!(
        matches!(
            identifier,
            "com.zmair.kivio" | "com.zmair.kivio.dev" | "com.zmair.kivio.test"
        ),
        "unsupported Kivio identity"
    );
    println!("cargo:rustc-env=KIVIO_APP_IDENTIFIER={identifier}");

    // Share package discovery with Vite: every bundled manifest is included in the native catalog.
    println!("cargo:rerun-if-changed=../extensions");
    let mut ids = Vec::new();
    for entry in std::fs::read_dir("../extensions").expect("extension directory") {
        let manifest = entry.expect("extension entry").path().join("manifest.json");
        if !manifest.is_file() {
            continue;
        }
        let data: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest).unwrap()).expect("extension manifest");
        let id = data["id"].as_str().expect("extension id");
        assert!(data["apiVersion"] == 1, "unsupported extension API: {id}");
        assert!(
            id.starts_with(|c: char| c.is_ascii_lowercase())
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "invalid extension id"
        );
        assert!(
            !ids.contains(&id.to_owned()),
            "duplicate extension id: {id}"
        );
        ids.push(id.to_owned());
    }
    ids.sort();
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(
        out.join("extension_ids.json"),
        serde_json::to_vec(&ids).unwrap(),
    )
    .unwrap();

    // Embed the shipped expert profiles in every desktop binary, including portable builds.
    let directory = std::path::Path::new("resources/experts");
    println!("cargo:rerun-if-changed={}", directory.display());
    let mut experts = Vec::new();
    for entry in std::fs::read_dir(directory).expect("expert directory") {
        let path = entry.expect("expert entry").path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let bytes = std::fs::read(&path).expect("expert file");
            let expert: serde_json::Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("invalid expert {}: {error}", path.display()));
            experts.push(expert);
        }
    }
    experts.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    std::fs::write(
        out.join("experts.json"),
        serde_json::to_vec(&experts).unwrap(),
    )
    .unwrap();

    // tauri-build does not track the ICO used by the Windows resource compiler.
    // Without this, incremental builds can keep the old icon inside the EXE.
    println!("cargo:rerun-if-changed=icons");

    // Tauri 构建脚本：在编译时生成 Tauri 应用所需的上下文和资源配置
    let attributes = tauri_build::Attributes::new();
    let attributes = if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg=/STACK:8388608");
        // tauri-winres embeds its manifest only into bin targets, leaving the
        // libtest harness unable to resolve Common Controls v6 imports at startup
        // (STATUS_ENTRYPOINT_NOT_FOUND). Embed the same dependency through the
        // linker for every executable, and disable the duplicate resource manifest.
        // https://github.com/tauri-apps/tauri/issues/13419
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
        attributes.windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest())
    } else {
        attributes
    };
    tauri_build::try_build(attributes).expect("Tauri build setup failed");

    // A fixed Windows runtime adds resources outside the configured map.
    let extra_runtime = target == Target::Windows
        && matches!(
            config.bundle.windows.webview_install_mode,
            WebviewInstallMode::FixedRuntime { .. }
        );
    if let Some(BundleResources::Map(mappings)) = &config.bundle.resources {
        if !extra_runtime {
            let out_dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
            let target_dir = out_dir
                .ancestors()
                .find(|path| path.file_name() == Some(std::ffi::OsStr::new("build")))
                .and_then(std::path::Path::parent)
                .expect("Cargo output directory");
            let mappings: Vec<_> = mappings
                .iter()
                .map(|(source, target)| {
                    (
                        source.as_str(),
                        resource_relpath(std::path::Path::new(target)),
                    )
                })
                .collect();
            resources::prune_mapped_directories(&mappings, std::path::Path::new("."), target_dir)
                .expect("prune bundled resources");
        }
    }

    // ScreenCaptureKit 桥接层依赖 Swift Concurrency runtime（libswift_Concurrency.dylib）。
    // 上游 screencapturekit crate 的 build.rs 只在装了完整 Xcode.app 的机器上能找到该 dylib
    // （rpath 写死到 `<xcode>/Toolchains/XcodeDefault.xctoolchain/usr/lib/...`）。
    // 仅装 CommandLineTools 的环境下原 rpath 找不到 → 启动时 dyld Library not loaded。
    //
    // 对策：补一条 `/usr/lib/swift` rpath。该路径在 macOS 12+ 由 dyld shared cache 提供，
    // 系统级 swift runtime 始终在那；不要再加 CommandLineTools 的 swift-5.5 路径，
    // 否则会同时加载两份 runtime，产生 "Class implemented in both" objc 警告。
    #[cfg(target_os = "macos")]
    {
        println!("cargo:rustc-link-arg=-Wl,-rpath,/usr/lib/swift");
    }
}
