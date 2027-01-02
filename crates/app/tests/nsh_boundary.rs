//! Static ADR-081 boundary checks. These tests never start a GUI or PTY.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

const NSH_UI_REPOSITORY: &str = "https://github.com/native-shell/nsh-ui";
const NSH_UI_TAG: &str = "v0.3.0";
const WORKSPACE_PACKAGES: &[&str] = &[
  "ghostty-vt-sys",
  "zhimaterm-app",
  "zhimaterm-base",
  "zhimaterm-local",
  "zhimaterm-session",
  "zhimaterm-terminal",
  "zhimaterm-ui",
];
const ALLOWED_INTERNAL_EDGES: &[(&str, &str)] = &[
  ("zhimaterm-app", "zhimaterm-base"),
  ("zhimaterm-app", "zhimaterm-local"),
  ("zhimaterm-app", "zhimaterm-session"),
  ("zhimaterm-app", "zhimaterm-terminal"),
  ("zhimaterm-app", "zhimaterm-ui"),
  ("zhimaterm-local", "zhimaterm-base"),
  ("zhimaterm-session", "zhimaterm-base"),
  ("zhimaterm-session", "zhimaterm-local"),
  ("zhimaterm-session", "zhimaterm-terminal"),
  ("zhimaterm-terminal", "ghostty-vt-sys"),
  ("zhimaterm-terminal", "zhimaterm-base"),
  ("zhimaterm-ui", "zhimaterm-base"),
];

#[derive(Debug)]
struct Manifest {
  path: PathBuf,
  package: String,
  dependencies: Vec<(String, String)>,
}

impl Manifest {
  fn dependency(&self, name: &str) -> Option<&str> {
    self
      .dependencies
      .iter()
      .find_map(|(key, value)| (key == name).then_some(value.as_str()))
  }
}

#[derive(Debug)]
struct LockPackage {
  name: String,
  version: String,
  source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GraphDependency {
  alias: String,
  package_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct GraphNode {
  package: String,
  dependencies: Vec<GraphDependency>,
}

#[derive(Debug, Default)]
struct DependencyGraph {
  workspace: BTreeSet<String>,
  nodes: BTreeMap<String, GraphNode>,
}

impl DependencyGraph {
  fn package_name(&self, package_id: &str) -> &str {
    &self
      .nodes
      .get(package_id)
      .unwrap_or_else(|| panic!("dependency graph is missing package {package_id}"))
      .package
  }

  fn workspace_names(&self) -> BTreeSet<String> {
    self
      .workspace
      .iter()
      .map(|package_id| self.package_name(package_id).to_owned())
      .collect()
  }

  fn internal_edges(&self) -> BTreeSet<(String, String)> {
    let mut edges = BTreeSet::new();
    for package_id in &self.workspace {
      let node = self
        .nodes
        .get(package_id)
        .unwrap_or_else(|| panic!("dependency graph is missing workspace package {package_id}"));
      for dependency in &node.dependencies {
        if self.workspace.contains(&dependency.package_id) {
          edges.insert((
            node.package.clone(),
            self.package_name(&dependency.package_id).to_owned(),
          ));
        }
      }
    }
    edges
  }

  fn reaches_nsh(&self, package_id: &str) -> bool {
    let mut pending = vec![package_id.to_owned()];
    let mut seen = BTreeSet::new();
    while let Some(current) = pending.pop() {
      if !seen.insert(current.clone()) {
        continue;
      }
      let Some(node) = self.nodes.get(&current) else {
        continue;
      };
      if is_nsh_crate(&node.package) {
        return true;
      }
      pending.extend(node.dependencies.iter().map(|dependency| dependency.package_id.clone()));
    }
    false
  }
}

fn workspace_root() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR"))
    .ancestors()
    .nth(2)
    .expect("the app manifest lives under crates/app")
    .to_path_buf()
}

fn read(path: &Path) -> String {
  fs::read_to_string(path).unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn relative(root: &Path, path: &Path) -> String {
  path.strip_prefix(root).unwrap_or(path).display().to_string()
}

fn walk_files(root: &Path, out: &mut Vec<PathBuf>, accept: fn(&Path) -> bool) {
  fn visit(dir: &Path, out: &mut Vec<PathBuf>, accept: fn(&Path) -> bool) {
    if !dir.exists() {
      return;
    }
    let entries = fs::read_dir(dir).unwrap_or_else(|error| panic!("failed to scan {}: {error}", dir.display()));
    for entry in entries {
      let entry = entry.unwrap_or_else(|error| panic!("failed to scan {}: {error}", dir.display()));
      let path = entry.path();
      let name = entry.file_name();
      if path.is_dir() {
        if matches!(name.to_string_lossy().as_ref(), ".git" | ".task" | "target") {
          continue;
        }
        visit(&path, out, accept);
      } else if accept(&path) {
        out.push(path);
      }
    }
  }

  visit(root, out, accept);
}

fn is_rust_file(path: &Path) -> bool {
  path.extension().and_then(|extension| extension.to_str()) == Some("rs")
}

fn is_manifest(path: &Path) -> bool {
  path.file_name().and_then(|name| name.to_str()) == Some("Cargo.toml")
}

fn strip_toml_comment(line: &str) -> &str {
  let mut quote = None;
  let mut escaped = false;
  for (index, character) in line.char_indices() {
    if escaped {
      escaped = false;
      continue;
    }
    if quote == Some('"') && character == '\\' {
      escaped = true;
      continue;
    }
    if let Some(active) = quote {
      if character == active {
        quote = None;
      }
      continue;
    }
    if character == '"' || character == '\'' {
      quote = Some(character);
    } else if character == '#' {
      return &line[..index];
    }
  }
  line
}

fn toml_value(value: &str) -> String {
  value.trim().trim_matches('"').trim_matches('\'').to_owned()
}

fn toml_key(line: &str) -> Option<(&str, &str)> {
  let (key, value) = line.split_once('=')?;
  Some((key.trim().trim_matches('"').trim_matches('\''), value.trim()))
}

fn inline_field<'a>(value: &'a str, field: &str) -> Option<&'a str> {
  let body = value.trim().strip_prefix('{')?.strip_suffix('}')?;
  body.split(',').find_map(|part| {
    let (key, value) = part.split_once('=')?;
    (key.trim().trim_matches('"').trim_matches('\'') == field)
      .then(|| value.trim().trim_matches('"').trim_matches('\''))
  })
}

fn inline_version(value: &str) -> Option<&str> {
  inline_field(value, "version").or_else(|| {
    let trimmed = value.trim();
    (trimmed.starts_with('"') && trimmed.ends_with('"')).then(|| trimmed.trim_matches('"'))
  })
}

fn dependency_section(section: &str) -> bool {
  let section = section.trim();
  section == "[dependencies]"
    || section == "[dev-dependencies]"
    || section == "[build-dependencies]"
    || section.ends_with(".dependencies]")
    || section.ends_with(".dev-dependencies]")
    || section.ends_with(".build-dependencies]")
}

fn parse_manifest(path: &Path) -> Manifest {
  let text = read(path);
  let mut package = "(workspace)".to_owned();
  let mut section = String::new();
  let mut dependencies = Vec::new();

  for line in text.lines() {
    let line = strip_toml_comment(line).trim();
    if line.is_empty() {
      continue;
    }
    if line.starts_with('[') && line.ends_with(']') {
      section = line.to_owned();
      continue;
    }
    if section == "[package]" {
      if let Some(("name", value)) = toml_key(line) {
        package = toml_value(value);
      }
      continue;
    }
    if dependency_section(&section)
      && let Some((name, value)) = toml_key(line)
    {
      dependencies.push((name.to_owned(), value.to_owned()));
    }
  }

  Manifest {
    path: path.to_path_buf(),
    package,
    dependencies,
  }
}

fn workspace_manifests(root: &Path) -> Vec<Manifest> {
  let mut paths = Vec::new();
  walk_files(root, &mut paths, is_manifest);
  paths.sort();
  paths.iter().map(|path| parse_manifest(path)).collect()
}

fn cargo_metadata_graph(root: &Path) -> DependencyGraph {
  let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
  let output = Command::new(cargo)
    .current_dir(root)
    .args(["metadata", "--locked", "--format-version", "1"])
    .output()
    .expect("cargo metadata must be runnable");
  assert!(
    output.status.success(),
    "cargo metadata --locked --format-version 1 failed: {}\n{}",
    output.status,
    String::from_utf8_lossy(&output.stderr)
  );
  let metadata = serde_json::from_slice::<Value>(&output.stdout).expect("cargo metadata must emit valid JSON");
  parse_metadata_graph(&metadata)
}

fn parse_metadata_graph(metadata: &Value) -> DependencyGraph {
  let packages = metadata["packages"]
    .as_array()
    .expect("cargo metadata packages must be an array");
  let mut package_names = BTreeMap::new();
  for package in packages {
    let id = package["id"].as_str().expect("package id");
    let name = package["name"].as_str().expect("package name");
    package_names.insert(id.to_owned(), name.to_owned());
  }

  let workspace_members = metadata["workspace_members"]
    .as_array()
    .expect("cargo metadata workspace_members must be an array")
    .iter()
    .map(|id| id.as_str().expect("workspace member id").to_owned())
    .collect::<BTreeSet<_>>();
  let resolve_nodes = metadata["resolve"]["nodes"]
    .as_array()
    .expect("cargo metadata resolve.nodes must be an array");
  let mut nodes = BTreeMap::new();

  for node in resolve_nodes {
    let package_id = node["id"].as_str().expect("resolve node id");
    let package = package_names
      .get(package_id)
      .unwrap_or_else(|| panic!("resolve node refers to unknown package {package_id}"))
      .clone();
    let dependencies = node["deps"]
      .as_array()
      .expect("resolve node deps must be an array")
      .iter()
      .map(|dependency| {
        let alias = dependency["name"].as_str().expect("dependency alias");
        let target = dependency["pkg"].as_str().expect("dependency package id");
        assert!(
          package_names.contains_key(target),
          "dependency {alias} refers to unknown package {target}"
        );
        GraphDependency {
          alias: alias.to_owned(),
          package_id: target.to_owned(),
        }
      })
      .collect();
    nodes.insert(package_id.to_owned(), GraphNode { package, dependencies });
  }

  for package_id in &workspace_members {
    assert!(
      nodes.contains_key(package_id),
      "workspace package {package_id} is missing from resolve nodes"
    );
  }

  DependencyGraph {
    workspace: workspace_members,
    nodes,
  }
}

fn internal_edge_problems(graph: &DependencyGraph) -> Vec<String> {
  let expected_names = WORKSPACE_PACKAGES
    .iter()
    .map(|name| (*name).to_owned())
    .collect::<BTreeSet<_>>();
  let actual_names = graph.workspace_names();
  let expected_edges = ALLOWED_INTERNAL_EDGES
    .iter()
    .map(|(from, to)| ((*from).to_owned(), (*to).to_owned()))
    .collect::<BTreeSet<_>>();
  let actual_edges = graph.internal_edges();
  let mut problems = Vec::new();

  for name in expected_names.difference(&actual_names) {
    problems.push(format!("workspace package {name} disappeared"));
  }
  for name in actual_names.difference(&expected_names) {
    problems.push(format!("unexpected workspace package {name}"));
  }
  for edge in expected_edges.difference(&actual_edges) {
    problems.push(format!("missing allowed edge {} -> {}", edge.0, edge.1));
  }
  for edge in actual_edges.difference(&expected_edges) {
    problems.push(format!("unexpected internal edge {} -> {}", edge.0, edge.1));
  }

  problems
}

fn nsh_boundary_problems(graph: &DependencyGraph) -> Vec<String> {
  let mut problems = Vec::new();

  for (package_id, node) in &graph.nodes {
    for dependency in &node.dependencies {
      let target = graph.package_name(&dependency.package_id);
      if !is_nsh_crate(target) || is_nsh_crate(&node.package) {
        continue;
      }
      let allowed_source =
        graph.workspace.contains(package_id) && matches!(node.package.as_str(), "zhimaterm-app" | "zhimaterm-ui");
      if !allowed_source {
        problems.push(format!(
          "{} depends on nsh package {target} through dependency alias {}",
          node.package, dependency.alias
        ));
      }
    }
  }

  for package_id in &graph.workspace {
    let package = graph.package_name(package_id);
    if !matches!(package, "zhimaterm-app" | "zhimaterm-ui") && graph.reaches_nsh(package_id) {
      problems.push(format!("{package} can reach nsh transitively"));
    }
  }

  problems
}

fn is_nsh_crate(name: &str) -> bool {
  name.starts_with("nsh-") || name == "nsh"
}

fn is_gpui_crate(name: &str) -> bool {
  name == "gpui" || name.starts_with("gpui_") || name.starts_with("gpui-")
}

fn lock_packages(root: &Path) -> Vec<LockPackage> {
  let text = read(&root.join("Cargo.lock"));
  let mut packages = Vec::new();
  let mut name = None;
  let mut version = None;
  let mut source = None;

  let flush = |packages: &mut Vec<LockPackage>,
               name: &mut Option<String>,
               version: &mut Option<String>,
               source: &mut Option<String>| {
    if let (Some(name), Some(version)) = (name.take(), version.take()) {
      packages.push(LockPackage {
        name,
        version,
        source: source.take(),
      });
    } else {
      source.take();
    }
  };

  for line in text.lines() {
    let line = line.trim();
    if line == "[[package]]" {
      flush(&mut packages, &mut name, &mut version, &mut source);
      continue;
    }
    if let Some(("name", value)) = toml_key(line) {
      name = Some(toml_value(value));
    } else if let Some(("version", value)) = toml_key(line) {
      version = Some(toml_value(value));
    } else if let Some(("source", value)) = toml_key(line) {
      source = Some(toml_value(value));
    }
  }
  flush(&mut packages, &mut name, &mut version, &mut source);
  packages
}

fn git_tracked_paths(root: &Path) -> Vec<String> {
  let output = Command::new("git")
    .arg("-C")
    .arg(root)
    .args(["ls-files", "-z"])
    .output()
    .expect("git ls-files must be available in the repository");
  assert!(output.status.success(), "git ls-files failed: {}", output.status);
  output
    .stdout
    .split(|byte| *byte == 0)
    .filter(|path| !path.is_empty())
    .map(|path| String::from_utf8_lossy(path).into_owned())
    .collect()
}

fn path_mentions_gpui(path: &str) -> bool {
  path
    .split(['/', '\\'])
    .any(|component| component.contains("gpui") || component.contains("gpui_platform"))
}

fn code_only(source: &str) -> String {
  let bytes = source.as_bytes();
  let mut output = String::with_capacity(source.len());
  let mut index = 0;

  while index < bytes.len() {
    if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'/') {
      index += 2;
      while index < bytes.len() && bytes[index] != b'\n' {
        index += 1;
      }
      output.push(' ');
      continue;
    }
    if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
      let mut depth = 1;
      index += 2;
      while index < bytes.len() && depth > 0 {
        if bytes[index] == b'/' && bytes.get(index + 1) == Some(&b'*') {
          depth += 1;
          index += 2;
        } else if bytes[index] == b'*' && bytes.get(index + 1) == Some(&b'/') {
          depth -= 1;
          index += 2;
        } else {
          index += 1;
        }
      }
      output.push(' ');
      continue;
    }
    if bytes[index] == b'"' {
      index += 1;
      while index < bytes.len() {
        if bytes[index] == b'\\' {
          index = (index + 2).min(bytes.len());
        } else if bytes[index] == b'"' {
          index += 1;
          break;
        } else {
          index += 1;
        }
      }
      output.push(' ');
      continue;
    }
    if bytes[index] == b'\'' && index + 2 < bytes.len() && bytes[index + 2] == b'\'' {
      index += 3;
      output.push(' ');
      continue;
    }
    let character = source[index..].chars().next().expect("valid UTF-8 source");
    output.push(character);
    index += character.len_utf8();
  }

  output
}

fn source_mentions_nsh(code: &str) -> bool {
  [
    "nsh_core",
    "nsh_base",
    "nsh_ui",
    "nsh_platform",
    "nsh_testing",
    "nsh_engine",
    "nsh::",
    "nsh-",
    "nsh!",
  ]
  .iter()
  .any(|needle| code.contains(needle))
    || word_boundary(code, "nsh")
}

fn word_boundary(text: &str, word: &str) -> bool {
  text.match_indices(word).any(|(index, _)| {
    let before = text[..index].chars().next_back();
    let after = text[index + word.len()..].chars().next();
    !before.is_some_and(|character| character.is_alphanumeric() || character == '_')
      && !after.is_some_and(|character| character.is_alphanumeric() || character == '_')
  })
}

fn source_has_gpui(code: &str) -> bool {
  word_boundary(code, "gpui") || code.contains("gpui_platform")
}

fn rust_test_names(root: &Path) -> BTreeSet<String> {
  let mut paths = Vec::new();
  walk_files(&root.join("crates"), &mut paths, is_rust_file);
  walk_files(&root.join("ffi"), &mut paths, is_rust_file);
  paths
    .into_iter()
    .flat_map(|path| collect_rust_test_names(&code_only(&read(&path))))
    .collect()
}

fn collect_rust_test_names(source: &str) -> BTreeSet<String> {
  let mut names = BTreeSet::new();
  let lines = source.lines().collect::<Vec<_>>();

  for (index, line) in lines.iter().enumerate() {
    let line = line.trim();
    if !is_test_attribute(line) {
      continue;
    }
    for candidate in lines.iter().skip(index + 1).take(12) {
      if let Some(name) = function_name(candidate) {
        names.insert(name.to_owned());
        break;
      }
    }
  }

  for marker in ["contract!", "reflow!"] {
    let mut offset = 0;
    while let Some(relative) = source[offset..].find(marker) {
      let start = offset + relative;
      let after = source[start + marker.len()..].trim_start();
      if let Some(after) = after.strip_prefix('(') {
        let name = leading_identifier(after.trim_start());
        if !name.is_empty() {
          names.insert(name.to_owned());
        }
      }
      offset = start + marker.len();
    }
  }

  names
}

fn is_test_attribute(line: &str) -> bool {
  ["#[test]", "#[tokio::test", "#[nsh_testing::test"]
    .iter()
    .any(|attribute| line.starts_with(attribute))
}

fn function_name(line: &str) -> Option<&str> {
  let (_, after) = line.split_once("fn ")?;
  let name = leading_identifier(after.trim_start());
  (!name.is_empty()).then_some(name)
}

fn leading_identifier(text: &str) -> &str {
  let length = text
    .chars()
    .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
    .count();
  &text[..length]
}

fn backticked_values(text: &str) -> Vec<&str> {
  let mut values = Vec::new();
  let mut rest = text;
  while let Some(start) = rest.find('`') {
    let after = &rest[start + 1..];
    let Some(end) = after.find('`') else {
      break;
    };
    values.push(&after[..end]);
    rest = &after[end + 1..];
  }
  values
}

fn evidence_status_tags(status: &str) -> Option<Vec<&str>> {
  const TAGS: &[&str] = &[
    "auto",
    "manual-unverified",
    "platform-unverified",
    "perf-unverified",
    "implementation-deferred",
    "unverified",
  ];
  let tags = status.split(" + ").map(str::trim).collect::<Vec<_>>();
  (!tags.is_empty() && tags.iter().all(|tag| TAGS.contains(tag))).then_some(tags)
}

fn has_unverified_tag(tags: &[&str]) -> bool {
  tags
    .iter()
    .any(|tag| *tag == "unverified" || tag.ends_with("-unverified") || *tag == "implementation-deferred")
}

fn aggregate_failure(what: &str, problems: &[String]) {
  if !problems.is_empty() {
    let shown = problems.iter().take(24).cloned().collect::<Vec<_>>().join("\n  - ");
    panic!("{what} ({} violation(s)):\n  - {shown}", problems.len());
  }
}

#[test]
fn workspace_has_no_gpui_dependencies() {
  let root = workspace_root();
  let manifests = workspace_manifests(&root);
  let graph = cargo_metadata_graph(&root);
  let mut problems = Vec::new();

  for manifest in &manifests {
    for (name, _) in &manifest.dependencies {
      if is_gpui_crate(name) {
        problems.push(format!(
          "{} declares direct dependency {name}",
          relative(&root, &manifest.path)
        ));
      }
    }
  }
  for node in graph.nodes.values() {
    if node.package.contains("gpui") {
      problems.push(format!("resolved dependency graph contains package {}", node.package));
    }
  }
  for package in lock_packages(&root) {
    if is_gpui_crate(&package.name) {
      problems.push(format!("Cargo.lock contains {}", package.name));
    }
  }

  let mut workspace_files = Vec::new();
  walk_files(&root, &mut workspace_files, |_| true);
  for path in workspace_files {
    let relative = relative(&root, &path);
    if path_mentions_gpui(&relative) {
      problems.push(format!("workspace path contains gpui: {relative}"));
    }
  }
  for path in git_tracked_paths(&root) {
    if path_mentions_gpui(&path) {
      problems.push(format!("git index path contains gpui: {path}"));
    }
  }

  aggregate_failure(
    "workspace still has gpui/gpui_platform paths or dependencies",
    &problems,
  );
}

#[test]
fn nsh_is_confined_to_app_and_ui() {
  let root = workspace_root();
  let graph = cargo_metadata_graph(&root);
  let mut problems = internal_edge_problems(&graph);
  problems.extend(nsh_boundary_problems(&graph));

  aggregate_failure(
    "cargo metadata dependency graph violates ADR-081 internal edges or nsh confinement",
    &problems,
  );
}

#[test]
fn allowed_internal_edge_table_is_canonical() {
  let expected = WORKSPACE_PACKAGES.iter().copied().collect::<BTreeSet<_>>();
  assert_eq!(
    expected.len(),
    WORKSPACE_PACKAGES.len(),
    "workspace package table has duplicates"
  );
  assert!(
    WORKSPACE_PACKAGES.windows(2).all(|pair| pair[0] < pair[1]),
    "workspace packages must be sorted by package name"
  );

  let mut edges = BTreeSet::new();
  let mut previous = None;
  for (from, to) in ALLOWED_INTERNAL_EDGES {
    assert!(expected.contains(from), "edge source {from} is not a workspace package");
    assert!(expected.contains(to), "edge target {to} is not a workspace package");
    assert_ne!(from, to, "internal edge must not be a self edge");
    assert!(edges.insert((*from, *to)), "duplicate internal edge {from} -> {to}");
    assert!(
      previous.is_none_or(|edge| edge < (*from, *to)),
      "internal edge table must be sorted by source and target"
    );
    previous = Some((*from, *to));
  }
}

#[test]
fn renamed_dependencies_use_resolved_package_not_alias() {
  let metadata = serde_json::json!({
    "packages": [
      { "id": "path+app", "name": "zhimaterm-app" },
      { "id": "path+ui", "name": "zhimaterm-ui" },
      { "id": "path+base", "name": "zhimaterm-base" },
      { "id": "registry+nsh-core", "name": "nsh-core" }
    ],
    "workspace_members": ["path+app", "path+ui", "path+base"],
    "resolve": {
      "nodes": [
        {
          "id": "path+app",
          "deps": [{ "name": "shell_ui", "pkg": "path+ui" }]
        },
        { "id": "path+ui", "deps": [] },
        {
          "id": "path+base",
          "deps": [{ "name": "toolkit", "pkg": "registry+nsh-core" }]
        },
        { "id": "registry+nsh-core", "deps": [] }
      ]
    }
  });
  let graph = parse_metadata_graph(&metadata);

  assert!(
    graph
      .internal_edges()
      .contains(&("zhimaterm-app".to_owned(), "zhimaterm-ui".to_owned())),
    "an internal dependency must be matched by its resolved package id, not alias"
  );
  let problems = nsh_boundary_problems(&graph);
  assert!(
    problems.iter().any(|problem| {
      problem.contains("zhimaterm-base") && problem.contains("nsh-core") && problem.contains("toolkit")
    }),
    "a renamed nsh dependency must be detected by its resolved package identity: {problems:?}"
  );
}

#[test]
fn nsh_versions_are_pinned_as_one_set() {
  let root = workspace_root();
  let manifests = workspace_manifests(&root);
  let mut problems = Vec::new();
  let expected = [
    "nsh-core",
    "nsh-base",
    "nsh-ui",
    "nsh-platform-macos",
    "nsh-platform-windows",
    "nsh-platform-linux",
    "nsh-testing",
    "nsh-engine",
  ];

  for name in expected {
    let declarations = manifests
      .iter()
      .filter_map(|manifest| manifest.dependency(name).map(|value| (manifest, value)))
      .collect::<Vec<_>>();
    if declarations.is_empty() {
      problems.push(format!("no manifest declares {name}"));
      continue;
    }
    for (manifest, value) in declarations {
      if name == "nsh-ui" {
        if inline_field(value, "git") != Some(NSH_UI_REPOSITORY) || inline_field(value, "tag") != Some(NSH_UI_TAG) {
          problems.push(format!(
            "{} must pin nsh-ui to the official {NSH_UI_TAG} tag",
            relative(&root, &manifest.path)
          ));
        }
        if inline_field(value, "version").is_some() {
          problems.push(format!(
            "{} must not mix a registry version with the nsh-ui git tag",
            relative(&root, &manifest.path)
          ));
        }
      } else if inline_version(value) != Some("=0.12.0") {
        problems.push(format!(
          "{} declares {name} without an exact 0.12.0 pin",
          relative(&root, &manifest.path)
        ));
      }
    }
  }

  let locked = lock_packages(&root);
  for package in &locked {
    if package.name == "nsh-ui" {
      let source = package.source.as_deref().unwrap_or_default();
      if package.version != "0.3.0" || !source.contains(&format!("git+{NSH_UI_REPOSITORY}?tag={NSH_UI_TAG}#")) {
        problems.push(format!("Cargo.lock has nsh-ui {} from {}", package.version, source));
      }
    } else if is_nsh_crate(&package.name) && package.version != "0.12.0" {
      problems.push(format!("Cargo.lock has {} {}", package.name, package.version));
    }
  }

  aggregate_failure("nsh versions are not pinned as one compatible set", &problems);
}

#[test]
fn platform_minimums_are_declared() {
  let root = workspace_root();
  let mut problems = Vec::new();
  let plist = read(&root.join("packaging/Info.plist"));
  let lines = plist.lines().collect::<Vec<_>>();
  let minimum = lines
    .iter()
    .position(|line| line.trim() == "<key>LSMinimumSystemVersion</key>")
    .and_then(|index| lines.get(index + 1))
    .and_then(|line| {
      line
        .trim()
        .strip_prefix("<string>")
        .and_then(|value| value.strip_suffix("</string>"))
    });

  if minimum != Some("14.0") {
    problems.push(format!(
      "packaging/Info.plist LSMinimumSystemVersion is {minimum:?}, expected Some(\"14.0\")"
    ));
  }

  let design = read(&root.join("docs/context/nsh-ui-rewrite-design.md"));
  for platform in ["macOS | 14+", "Windows | 10 1809+", "Linux | GTK 4.14+"] {
    if !design.contains(platform) {
      problems.push(format!("nsh design does not declare platform minimum: {platform}"));
    }
  }

  aggregate_failure("nsh platform minimums are inconsistent", &problems);
}

#[test]
fn standalone_uses_native_platform_backend() {
  let root = workspace_root();
  let manifests = workspace_manifests(&root);
  let app = manifests
    .iter()
    .find(|manifest| manifest.package == "zhimaterm-app")
    .expect("app manifest");
  let mut problems = Vec::new();

  for name in ["nsh-platform-macos", "nsh-platform-windows", "nsh-platform-linux"] {
    if app.dependency(name).is_none() {
      problems.push(format!("app does not declare native backend {name}"));
    }
  }
  for manifest in &manifests {
    if manifest.dependencies.iter().any(|(name, _)| name.contains("gpui")) {
      problems.push(format!(
        "{} selects a gpui platform dependency",
        relative(&root, &manifest.path)
      ));
    }
  }
  if lock_packages(&root).iter().any(|package| package.name.contains("gpui")) {
    problems.push("Cargo.lock links a gpui platform backend".to_owned());
  }

  let main = read(&root.join("crates/app/src/main.rs"));
  for backend in ["nsh_platform_macos", "nsh_platform_windows", "nsh_platform_linux"] {
    if !main.contains(&format!("use {backend} as platform;")) {
      problems.push(format!("app entry point does not select {backend} on its target"));
    }
  }
  if code_only(&main).matches("platform::run_app(").count() != 1 {
    problems.push("app entry point must have exactly one native run_app call".to_owned());
  }

  aggregate_failure(
    "standalone app is not using the native nsh platform backends",
    &problems,
  );
}

#[test]
fn no_gpui_remaining_in_code_or_tests() {
  let root = workspace_root();
  let mut problems = Vec::new();

  let bdd = read(&root.join("docs/context/bdd-nsh-ui.md"));
  if !bdd.contains("#### Scenario: NSH-39 当前实现不再引用 gpui") {
    problems.push("NSH-39 scenario heading is missing or renamed".to_owned());
  }
  if !bdd.contains("GPUI 时期（历史资料，不作为当前实现指令）") {
    problems.push("NSH-39 must require the historical GPUI annotation policy".to_owned());
  }
  let mapping = bdd.lines().find(|line| line.trim_start().starts_with("| NSH-39 |"));
  if !mapping.is_some_and(|line| line.contains("`no_gpui_remaining_in_code_or_tests`")) {
    problems.push("NSH-39 mapping must name no_gpui_remaining_in_code_or_tests".to_owned());
  }

  let mut rust_files = Vec::new();
  walk_files(&root.join("crates"), &mut rust_files, is_rust_file);
  walk_files(&root.join("ffi"), &mut rust_files, is_rust_file);
  let boundary_test = root.join("crates/app/tests/nsh_boundary.rs");
  rust_files.retain(|path| path != &boundary_test);

  for path in rust_files {
    let code = code_only(&read(&path));
    if source_has_gpui(&code) {
      problems.push(format!(
        "active Rust source references gpui: {}",
        relative(&root, &path)
      ));
    }
  }

  let mut config_files = vec![root.join("Taskfile.yml"), root.join("nsh.json")];
  walk_files(&root.join(".github"), &mut config_files, |_| true);
  for path in config_files.into_iter().filter(|path| path.exists()) {
    let text = read(&path);
    if text.contains("gpui") || text.contains("gpui_platform") {
      problems.push(format!(
        "build/CI configuration references gpui: {}",
        relative(&root, &path)
      ));
    }
  }

  aggregate_failure(
    "NSH-39 still finds gpui references in code, tests, or build configuration",
    &problems,
  );
}

#[test]
fn bdd_mapping_names_only_existing_tests_and_marks_unverified_evidence() {
  let root = workspace_root();
  let bdd = read(&root.join("docs/context/bdd-nsh-ui.md"));
  let test_names = rust_test_names(&root);
  let mut rows = BTreeMap::<String, (String, String)>::new();
  let mut problems = Vec::new();
  let mut in_mapping = false;
  let mut saw_mapping = false;

  for line in bdd.lines() {
    let line = line.trim();
    if line == "## 场景 → 测试映射" {
      in_mapping = true;
      saw_mapping = true;
      continue;
    }
    if in_mapping && line.starts_with("## ") {
      break;
    }
    if !in_mapping || !line.starts_with("| NSH-") {
      continue;
    }

    let columns = line.split('|').map(str::trim).collect::<Vec<_>>();
    if columns.len() != 6 || !columns[0].is_empty() || !columns[5].is_empty() {
      problems.push(format!("malformed mapping row: {line}"));
      continue;
    }
    let scenario = columns[1].to_owned();
    let tests = columns[2].to_owned();
    let status = columns[3].to_owned();
    let evidence = columns[4];
    if evidence.contains('`') || status.contains('`') {
      problems.push(format!("{scenario} uses backticks outside the test column"));
    }
    if rows.insert(scenario.clone(), (tests, status)).is_some() {
      problems.push(format!("{scenario} has more than one mapping row"));
    }
  }

  if !saw_mapping {
    problems.push("BDD mapping section is missing".to_owned());
  }

  for number in 1..=42 {
    let scenario = format!("NSH-{number:02}");
    let Some((tests, status)) = rows.remove(&scenario) else {
      problems.push(format!("{scenario} is missing from the mapping"));
      continue;
    };
    let names = backticked_values(&tests);
    for name in &names {
      if !test_names.contains(*name) {
        problems.push(format!("{scenario} names unknown Rust test {name}"));
      }
    }
    let Some(tags) = evidence_status_tags(&status) else {
      problems.push(format!("{scenario} has invalid status tags: {status}"));
      continue;
    };
    if tags.contains(&"auto") && names.is_empty() {
      problems.push(format!("{scenario} is marked auto without a real test name"));
    }
    if names.is_empty() && !has_unverified_tag(&tags) {
      problems.push(format!("{scenario} has no test and no explicit unverified marker"));
    }
    if !tags.contains(&"auto") && !has_unverified_tag(&tags) {
      problems.push(format!("{scenario} lacks an explicit unverified marker"));
    }
  }
  for scenario in rows.keys() {
    problems.push(format!("unexpected mapping row {scenario}"));
  }

  aggregate_failure(
    "BDD test mapping is not backed by real tests and explicit unverified evidence",
    &problems,
  );
}

#[test]
fn domain_crates_have_zero_nsh_or_gpui_source_references() {
  let root = workspace_root();
  let mut problems = Vec::new();
  let boundary_test = root.join("crates/app/tests/nsh_boundary.rs");

  for crate_name in ["base", "terminal", "local", "session"] {
    let mut paths = Vec::new();
    walk_files(&root.join("crates").join(crate_name), &mut paths, is_rust_file);
    for path in paths {
      if path == boundary_test {
        continue;
      }
      let code = code_only(&read(&path));
      if source_has_gpui(&code) {
        problems.push(format!("domain source references gpui: {}", relative(&root, &path)));
      }
      if source_mentions_nsh(&code) {
        problems.push(format!("domain source references nsh: {}", relative(&root, &path)));
      }
    }
  }

  aggregate_failure("domain crates must remain UI-framework agnostic", &problems);
}
