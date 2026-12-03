use zhimaterm_base::diagnostics::{BuildInfo, init_at};

/// 走真实 hook：panic 后目录里必须出现带 payload、location 和 backtrace 的报告。
/// 放在独立集成测试进程里，避免全局 hook 干扰其他并行单测。
#[test]
fn panic_hook_writes_a_report() {
  let dir = std::env::temp_dir().join(format!("zhimaterm-diagnostics-hook-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).expect("create temp dir");
  let diagnostics = init_at(
    dir.clone(),
    BuildInfo {
      name: "zhimaterm-test",
      version: "0.0.0",
    },
  )
  .expect("init diagnostics");
  assert_eq!(diagnostics.dir(), dir.as_path());

  let result = std::panic::catch_unwind(|| panic!("diagnostics hook smoke"));
  assert!(result.is_err(), "panic 必须被测试接住");

  let report = std::fs::read_dir(&dir)
    .expect("read diagnostics dir")
    .flatten()
    .find(|entry| entry.file_name().to_string_lossy().starts_with("panic-"))
    .expect("panic report file");
  let contents = std::fs::read_to_string(report.path()).expect("read panic report");
  assert!(contents.contains("diagnostics hook smoke"), "{contents}");
  assert!(contents.contains("app=zhimaterm-test 0.0.0"), "{contents}");
  assert!(contents.contains("location="), "{contents}");
  assert!(contents.contains("backtrace:"), "{contents}");
}
