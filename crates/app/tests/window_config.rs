//! nsh.json 的窗口尺寸是 Rust 根的唯一来源，首帧标题更新不得覆盖 minSize。

use nsh_engine::Root;

fn read(path: &str) -> String {
  std::fs::read_to_string(format!("{}/{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn nsh_window_options_drive_the_rust_root_without_a_second_min_size() {
  let config: serde_json::Value = serde_json::from_str(include_str!("../../../nsh.json")).unwrap();
  let window_json = config.get("window").expect("nsh.json window").to_string();
  let root = Root::of::<zhimaterm_app::App>().main_window_json(&window_json);
  let window = root.main_window_ref().expect("window options reach Root");
  let min = window.attributes.min_size.flatten().expect("minSize reaches Root");
  assert_eq!((min.width.0, min.height.0), (640.0, 320.0));

  let main = read("src/main.rs");
  assert!(
    main.contains("main_window_json"),
    "入口必须把 nsh.json window 交给 Rust 根"
  );
  assert!(main.contains("default_window_size"), "入口初始尺寸也由同一份 JSON 读取");
  assert!(!main.contains("size: (1280, 720)"), "不得保留第二份窗口尺寸常量");

  let shell = read("src/shell.rs");
  let shell_impl = shell
    .rsplit_once("#[cfg(test)]")
    .map_or(shell.as_str(), |(impl_part, _)| impl_part);
  assert!(
    !shell_impl.contains("attributes.min_size"),
    "首帧标题 WindowAttributes 不得覆盖 nsh.json minSize"
  );
  assert!(
    shell_impl.contains("let _ = title_state.focus_rev.get();"),
    "原生窗口标题订阅分屏焦点变化"
  );
}
