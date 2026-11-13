use std::collections::HashSet;
use std::fs;
use std::io::Write;

use arx_utils::{
    cmd_cp, cmd_diff, cmd_diff_extended, cmd_rm, collect_all_element_fields, collect_all_paths,
    collect_element_fields, find_element_ranges, find_package_ranges, ls_collect, normalise_path,
    parse_cp_args, parse_ls_args, parse_rm_args, parse_sort_args, cmd_sort, CpGroup,
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Shared ARXML fixtures
// ---------------------------------------------------------------------------

/// Minimal ARXML with a flat list of three top-level packages.
const FLAT_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Alpha</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Beta</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Gamma</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// ARXML with nested packages and ELEMENTS entries.
const NESTED_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Components</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>MyComponent</SHORT-NAME>
            </APPLICATION-SW-COMPONENT-TYPE>
          </ELEMENTS>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>Interfaces</SHORT-NAME>
          <ELEMENTS>
            <SENDER-RECEIVER-INTERFACE>
              <SHORT-NAME>MySRInterface</SHORT-NAME>
            </SENDER-RECEIVER-INTERFACE>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Types</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// ARXML with deeply nested named elements inside a single top-level
/// ELEMENTS entry (cluster -> variant -> channel -> triggerings), with
/// unnamed wrapper/collection tags in between (e.g. `PHYSICAL-CHANNELS`).
/// Used to exercise `-E` (deep element traversal) and `-t` (type filter).
const DEEP_ELEMENTS_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Network</SHORT-NAME>
          <ELEMENTS>
            <ETHERNET-CLUSTER>
              <SHORT-NAME>MyCluster</SHORT-NAME>
              <ETHERNET-CLUSTER-VARIANTS>
                <ETHERNET-CLUSTER-CONDITIONAL>
                  <SHORT-NAME>Variant1</SHORT-NAME>
                  <PHYSICAL-CHANNELS>
                    <ETHERNET-PHYSICAL-CHANNEL>
                      <SHORT-NAME>Channel1</SHORT-NAME>
                      <I-SIGNAL-TRIGGERINGS>
                        <I-SIGNAL-TRIGGERING>
                          <SHORT-NAME>Trig1</SHORT-NAME>
                        </I-SIGNAL-TRIGGERING>
                        <I-SIGNAL-TRIGGERING>
                          <SHORT-NAME>Trig2</SHORT-NAME>
                        </I-SIGNAL-TRIGGERING>
                      </I-SIGNAL-TRIGGERINGS>
                    </ETHERNET-PHYSICAL-CHANNEL>
                  </PHYSICAL-CHANNELS>
                </ETHERNET-CLUSTER-CONDITIONAL>
              </ETHERNET-CLUSTER-VARIANTS>
            </ETHERNET-CLUSTER>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Types</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// ARXML with two sibling APPLICATION-RECORD-DATA-TYPEs, each with its own
/// nested <ELEMENTS> block of APPLICATION-RECORD-ELEMENTs — the same tag
/// name ("ELEMENTS") as the enclosing package's own ELEMENTS block.
/// Regression fixture for a parser-state leak where closing the inner
/// ELEMENTS was mistaken for closing the package's outer ELEMENTS, causing
/// every sibling after the first record type to be silently dropped.
const NESTED_ELEMENTS_TAG_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Pkg</SHORT-NAME>
      <ELEMENTS>
        <APPLICATION-RECORD-DATA-TYPE>
          <SHORT-NAME>Record1</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>Elem1a</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
          </ELEMENTS>
        </APPLICATION-RECORD-DATA-TYPE>
        <APPLICATION-RECORD-DATA-TYPE>
          <SHORT-NAME>Record2</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>Elem2a</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
          </ELEMENTS>
        </APPLICATION-RECORD-DATA-TYPE>
      </ELEMENTS>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// ARXML where a package has BOTH its own ELEMENTS *and* nested
/// AR-PACKAGES, with ELEMENTS declared *after* the nested AR-PACKAGES block
/// (a valid ordering some real-world tools produce). Regression fixture for
/// a parser-state leak between package "frames".
const REVERSED_ORDER_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>PkgA</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>ElemA</SHORT-NAME>
            </APPLICATION-SW-COMPONENT-TYPE>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
      <ELEMENTS>
        <APPLICATION-SW-COMPONENT-TYPE>
          <SHORT-NAME>ElemRoot</SHORT-NAME>
        </APPLICATION-SW-COMPONENT-TYPE>
      </ELEMENTS>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Types</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// ARXML with several similarly-named sibling/nested packages, used to
/// exercise wildcard exclude patterns.
const WILDCARD_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>ComponentTypes</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>DummyA</SHORT-NAME>
          <AR-PACKAGES>
            <AR-PACKAGE>
              <SHORT-NAME>Sub</SHORT-NAME>
            </AR-PACKAGE>
          </AR-PACKAGES>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>DummyB</SHORT-NAME>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>Real</SHORT-NAME>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// Write content to a named file inside `dir` and return the full path string.
fn write_fixture(dir: &TempDir, name: &str, content: &str) -> String {
    let path = dir.path().join(name);
    let mut f = fs::File::create(&path).unwrap();
    f.write_all(content.as_bytes()).unwrap();
    path.to_str().unwrap().to_string()
}

// ---------------------------------------------------------------------------
// normalise_path
// ---------------------------------------------------------------------------

#[test]
fn normalise_path_strips_leading_slash() {
    assert_eq!(normalise_path("/Root/Components"), "Root/Components");
}

#[test]
fn normalise_path_no_slash_unchanged() {
    assert_eq!(normalise_path("Root/Components"), "Root/Components");
}

#[test]
fn normalise_path_strips_whitespace() {
    assert_eq!(normalise_path("  /Root  "), "Root");
}

#[test]
fn normalise_path_empty_string() {
    assert_eq!(normalise_path(""), "");
}

// ---------------------------------------------------------------------------
// parse_cp_args
// ---------------------------------------------------------------------------

fn s(s: &str) -> String {
    s.to_string()
}

#[test]
fn parse_cp_args_single_group() {
    let args = vec![s("/Root/Alpha"), s("--into"), s("out.arxml")];
    let (groups, rest) = parse_cp_args(&args);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].packages, vec!["Root/Alpha"]);
    assert_eq!(groups[0].output, "out.arxml");
    assert!(rest.is_none(), "expected no rest file, got {:?}", rest);
}

#[test]
fn parse_cp_args_multiple_packages_one_group() {
    let args = vec![s("/Alpha"), s("/Beta"), s("--into"), s("out.arxml")];
    let (groups, _) = parse_cp_args(&args);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].packages, vec!["Alpha", "Beta"]);
}

#[test]
fn parse_cp_args_multiple_groups() {
    let args = vec![
        s("/Alpha"), s("--into"), s("a.arxml"),
        s("/Beta"),  s("--into"), s("b.arxml"),
    ];
    let (groups, rest) = parse_cp_args(&args);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].packages, vec!["Alpha"]);
    assert_eq!(groups[0].output, "a.arxml");
    assert_eq!(groups[1].packages, vec!["Beta"]);
    assert_eq!(groups[1].output, "b.arxml");
    assert!(rest.is_none());
}

#[test]
fn parse_cp_args_with_rest() {
    let args = vec![
        s("/Alpha"), s("--into"), s("a.arxml"),
        s("--rest"), s("remainder.arxml"),
    ];
    let (groups, rest) = parse_cp_args(&args);
    assert_eq!(groups.len(), 1);
    assert_eq!(rest, Some(s("remainder.arxml")));
}

#[test]
fn parse_cp_args_normalises_paths() {
    // Paths with and without leading slash should both be normalised.
    let args = vec![s("Root/Alpha"), s("--into"), s("out.arxml")];
    let (groups, _) = parse_cp_args(&args);
    assert_eq!(groups[0].packages, vec!["Root/Alpha"]);
}

// ---------------------------------------------------------------------------
// ls_collect
// ---------------------------------------------------------------------------

#[test]
fn ls_default_shows_everything_packages_and_elements_any_depth() {
    // No filter, no max_depth, no type filter: the whole tree, unrestricted.
    // There's no more "-e"/"-E" gate — AR-PACKAGE is just one more tag.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/Root",
            "/Root/Components",
            "/Root/Components/MyComponent",
            "/Root/Interfaces",
            "/Root/Interfaces/MySRInterface",
            "/Types",
        ]
    );
}

#[test]
fn ls_default_shows_deeply_nested_elements_too() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(&path, None, None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/Root",
            "/Root/Network",
            "/Root/Network/MyCluster",
            "/Root/Network/MyCluster/Variant1",
            "/Root/Network/MyCluster/Variant1/Channel1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
            "/Types",
        ]
    );
}

#[test]
fn ls_nested_elements_tag_shows_all_sibling_record_types() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested_elements_tag.arxml", NESTED_ELEMENTS_TAG_ARXML);

    let result = ls_collect(&path, None, None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/Pkg",
            "/Pkg/Record1",
            "/Pkg/Record1/Elem1a",
            "/Pkg/Record2",
            "/Pkg/Record2/Elem2a",
        ]
    );

    let filtered =
        ls_collect(&path, None, None, &[], &[s("APPLICATION-RECORD-DATA-TYPE")]);
    assert_eq!(filtered, vec!["/Pkg/Record1", "/Pkg/Record2"]);
}

#[test]
fn ls_type_filter_ar_package_reproduces_package_only_listing() {
    // "AR-PACKAGE" is a type like any other: `-t AR-PACKAGE` is how you get
    // the old "packages only, no elements" behaviour.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, None, &[], &[s("AR-PACKAGE")]);
    assert_eq!(result, vec!["/Root", "/Root/Components", "/Root/Interfaces", "/Types"]);
}

#[test]
fn ls_max_depth_one_without_filter_shows_only_toplevel_packages() {
    // Without a filter, depth is measured from the implicit root, so
    // --max-depth 1 reproduces the old default output (top-level packages
    // only — elements are always nested deeper than that).
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let result = ls_collect(&path, None, Some(1), &[], &[]);
    assert_eq!(result, vec!["/Alpha", "/Beta", "/Gamma"]);
}

#[test]
fn ls_max_depth_one_without_filter_excludes_nested_packages_and_elements() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, Some(1), &[], &[]);
    assert_eq!(result, vec!["/Root", "/Types"]);
}

#[test]
fn ls_max_depth_zero_without_filter_shows_nothing() {
    // There's no real node for the implicit root, so --max-depth 0 without
    // a filter has nothing to show.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let result = ls_collect(&path, None, Some(0), &[], &[]);
    assert!(result.is_empty());
}

#[test]
fn ls_filter_max_depth_zero_shows_only_the_match_itself() {
    // Mirrors `find -maxdepth 0`: only the filter target itself.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, Some("/Root"), Some(0), &[], &[]);
    assert_eq!(result, vec!["/Root"]);
}

#[test]
fn ls_filter_max_depth_one_shows_match_and_direct_children() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, Some("/Root"), Some(1), &[], &[]);
    assert_eq!(result, vec!["/Root", "/Root/Components", "/Root/Interfaces"]);
}

#[test]
fn ls_filter_without_max_depth_shows_match_and_all_descendants() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, Some("/Root"), None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/Root",
            "/Root/Components",
            "/Root/Components/MyComponent",
            "/Root/Interfaces",
            "/Root/Interfaces/MySRInterface",
        ]
    );
}

#[test]
fn ls_filter_non_matching_returns_empty() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, Some("/DoesNotExist"), None, &[], &[]);
    assert!(result.is_empty());
}

#[test]
fn ls_filter_wildcard_matches_any_direct_child_segment() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    // "*" matches any single package segment ("Components"/"Interfaces"
    // here). max_depth 0 isolates "does the wildcard select the right
    // matches" from any further descendants.
    let result = ls_collect(&path, Some("/Root/*"), Some(0), &[], &[]);
    assert_eq!(result, vec!["/Root/Components", "/Root/Interfaces"]);
}

#[test]
fn ls_filter_wildcard_matches_some_siblings_but_not_others() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "wildcard.arxml", WILDCARD_ARXML);

    // The wildcard segment only matches "Dummy*" packages, "Real" (a
    // literal sibling that doesn't match) must be excluded even though it's
    // at the same depth.
    let result = ls_collect(&path, Some("/ComponentTypes/Dummy*"), None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/ComponentTypes/DummyA",
            "/ComponentTypes/DummyA/Sub",
            "/ComponentTypes/DummyB",
        ]
    );
}

#[test]
fn ls_filter_wildcard_reaches_into_element_hierarchy() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    // Wildcard segment standing in for "Variant1"; the filter reaches past
    // the owning AR-PACKAGE into the element hierarchy itself, and -t
    // narrows the (unlimited-depth) result to just the matching type.
    let result = ls_collect(
        &path,
        Some("/Root/Network/MyCluster/*/Channel1"),
        None,
        &[],
        &[s("I-SIGNAL-TRIGGERING")],
    );
    assert_eq!(
        result,
        vec![
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
        ]
    );
}

#[test]
fn ls_exclude_top_level_package() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let result = ls_collect(&path, None, None, &[s("/Beta")], &[]);
    assert_eq!(result, vec!["/Alpha", "/Gamma"]);
}

#[test]
fn ls_exclude_without_leading_slash_is_normalised() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let result = ls_collect(&path, None, None, &[s("Beta")], &[]);
    assert_eq!(result, vec!["/Alpha", "/Gamma"]);
}

#[test]
fn ls_exclude_nested_package_hides_it_and_its_descendants() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, None, &[s("/Root/Components")], &[s("AR-PACKAGE")]);
    assert_eq!(result, vec!["/Root", "/Root/Interfaces", "/Types"]);
}

#[test]
fn ls_exclude_parent_package_also_hides_children() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, None, &[s("/Root")], &[s("AR-PACKAGE")]);
    assert_eq!(result, vec!["/Types"]);
}

#[test]
fn ls_exclude_wildcard_matches_multiple_packages() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "wildcard.arxml", WILDCARD_ARXML);

    let result = ls_collect(&path, None, None, &[s("/ComponentTypes/Dummy*")], &[]);
    assert_eq!(result, vec!["/ComponentTypes", "/ComponentTypes/Real"]);
}

#[test]
fn ls_exclude_wildcard_also_hides_nested_descendants() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "wildcard.arxml", WILDCARD_ARXML);

    // DummyA/Sub must disappear too, even though the wildcard pattern only
    // directly matches "DummyA".
    let result = ls_collect(&path, None, None, &[s("ComponentTypes/Dummy*")], &[]);
    assert!(!result.contains(&"/ComponentTypes/DummyA/Sub".to_string()));
}

#[test]
fn ls_exclude_wildcard_no_match_returns_everything() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "wildcard.arxml", WILDCARD_ARXML);

    let without_exclude = ls_collect(&path, None, None, &[], &[]);
    let with_non_matching_exclude = ls_collect(&path, None, None, &[s("/ComponentTypes/Nope*")], &[]);
    assert_eq!(without_exclude, with_non_matching_exclude);
}

#[test]
fn ls_exclude_multiple_packages() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let result = ls_collect(&path, None, None, &[s("/Alpha"), s("/Gamma")], &[]);
    assert_eq!(result, vec!["/Beta"]);
}

#[test]
fn ls_exclude_also_hides_elements_underneath() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let result = ls_collect(&path, None, None, &[s("/Root/Components")], &[]);
    assert_eq!(
        result,
        vec!["/Root", "/Root/Interfaces", "/Root/Interfaces/MySRInterface", "/Types"]
    );
}

#[test]
fn ls_show_elements_handles_elements_declared_after_nested_packages() {
    // Regression: a package with both nested AR-PACKAGES *and* its own
    // ELEMENTS, where ELEMENTS is declared after AR-PACKAGES, must not leak
    // parser state into subsequent siblings.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "reversed.arxml", REVERSED_ORDER_ARXML);

    let result = ls_collect(&path, None, None, &[], &[]);
    assert_eq!(
        result,
        vec![
            "/Root",
            "/Root/PkgA",
            "/Root/PkgA/ElemA",
            "/Root/ElemRoot",
            "/Types",
        ],
        "Types must be a top-level package, not nested under Root: {:?}",
        result
    );
}

#[test]
fn ls_type_filter_matches_single_type() {
    // -t suppresses everything else (including AR-PACKAGE paths) — the user
    // wants a flat list of matching objects, not the surrounding structure.
    // Non-matching ancestors are still silently traversed to reach them.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(&path, None, None, &[], &[s("I-SIGNAL-TRIGGERING")]);
    assert_eq!(
        result,
        vec![
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
        ]
    );
}

#[test]
fn ls_type_filter_matches_multiple_types() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(
        &path,
        None,
        None,
        &[],
        &[s("I-SIGNAL-TRIGGERING"), s("ETHERNET-CLUSTER")],
    );
    assert_eq!(
        result,
        vec![
            "/Root/Network/MyCluster",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
        ]
    );
}

#[test]
fn ls_type_filter_no_match_returns_nothing() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(&path, None, None, &[], &[s("DOES-NOT-EXIST")]);
    assert!(result.is_empty(), "Expected no results, got {:?}", result);
}

#[test]
fn ls_filter_deep_into_element_hierarchy_without_max_depth() {
    // /filter/path may point *past* the owning AR-PACKAGE, deep into the
    // nested named-element hierarchy itself (e.g. targeting a specific
    // channel inside a cluster) — no special flag needed for this anymore.
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(
        &path,
        Some("/Root/Network/MyCluster/Variant1/Channel1"),
        None,
        &[],
        &[],
    );
    assert_eq!(
        result,
        vec![
            "/Root/Network/MyCluster/Variant1/Channel1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
        ]
    );
}

#[test]
fn ls_filter_deep_into_element_hierarchy_with_type_filter() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "deep.arxml", DEEP_ELEMENTS_ARXML);

    let result = ls_collect(
        &path,
        Some("/Root/Network/MyCluster/Variant1"),
        None,
        &[],
        &[s("I-SIGNAL-TRIGGERING")],
    );
    assert_eq!(
        result,
        vec![
            "/Root/Network/MyCluster/Variant1/Channel1/Trig1",
            "/Root/Network/MyCluster/Variant1/Channel1/Trig2",
        ]
    );
}


// ---------------------------------------------------------------------------

#[test]
fn find_package_ranges_finds_toplevel_package() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let targets: HashSet<&str> = ["Alpha"].iter().cloned().collect();
    let ranges = find_package_ranges(&path, &targets);

    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].path, "Alpha");

    // Verify the extracted bytes are valid XML containing the right SHORT-NAME.
    let raw = fs::read(&path).unwrap();
    let block = std::str::from_utf8(&raw[ranges[0].start as usize..ranges[0].end as usize]).unwrap();
    assert!(block.contains("<SHORT-NAME>Alpha</SHORT-NAME>"), "block: {}", block);
    assert!(block.trim_start().starts_with("<AR-PACKAGE>"), "block: {}", block);
    assert!(block.trim_end().ends_with("</AR-PACKAGE>"), "block: {}", block);
}

#[test]
fn find_package_ranges_finds_multiple_packages() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let targets: HashSet<&str> = ["Alpha", "Gamma"].iter().cloned().collect();
    let ranges = find_package_ranges(&path, &targets);

    assert_eq!(ranges.len(), 2);
    let paths: HashSet<&str> = ranges.iter().map(|r| r.path.as_str()).collect();
    assert!(paths.contains("Alpha"));
    assert!(paths.contains("Gamma"));
}

#[test]
fn find_package_ranges_nested_package() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let targets: HashSet<&str> = ["Root/Components"].iter().cloned().collect();
    let ranges = find_package_ranges(&path, &targets);

    assert_eq!(ranges.len(), 1);
    let raw = fs::read(&path).unwrap();
    let block = std::str::from_utf8(&raw[ranges[0].start as usize..ranges[0].end as usize]).unwrap();
    assert!(block.contains("MyComponent"));
}

#[test]
fn find_package_ranges_unknown_package_returns_empty() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    let targets: HashSet<&str> = ["DoesNotExist"].iter().cloned().collect();
    let ranges = find_package_ranges(&path, &targets);
    assert!(ranges.is_empty());
}

// ---------------------------------------------------------------------------
// cmd_cp
// ---------------------------------------------------------------------------

/// Parse an ARXML output file and return the SHORT-NAMEs of its top-level AR-PACKAGEs.
fn toplevel_package_names(path: &str) -> Vec<String> {
    ls_collect(path, None, Some(1), &[], &[])
        .into_iter()
        .map(|p| p.trim_start_matches('/').to_string())
        .collect()
}

#[test]
fn cmd_cp_single_package_produces_valid_arxml() {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "flat.arxml", FLAT_ARXML);
    let output = dir.path().join("out.arxml").to_str().unwrap().to_string();

    let groups = vec![CpGroup {
        packages: vec!["Alpha".to_string()],
        output: output.clone(),
    }];
    cmd_cp(&input, &groups, None);

    // Output must be valid enough for ls_collect to parse.
    let names = toplevel_package_names(&output);
    assert_eq!(names, vec!["Alpha"]);
}

#[test]
fn cmd_cp_multiple_packages_into_one_file() {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "flat.arxml", FLAT_ARXML);
    let output = dir.path().join("out.arxml").to_str().unwrap().to_string();

    let groups = vec![CpGroup {
        packages: vec!["Alpha".to_string(), "Gamma".to_string()],
        output: output.clone(),
    }];
    cmd_cp(&input, &groups, None);

    let names = toplevel_package_names(&output);
    assert_eq!(names, vec!["Alpha", "Gamma"]);
}

#[test]
fn cmd_cp_split_into_two_files() {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "flat.arxml", FLAT_ARXML);
    let out_a = dir.path().join("a.arxml").to_str().unwrap().to_string();
    let out_b = dir.path().join("b.arxml").to_str().unwrap().to_string();

    let groups = vec![
        CpGroup { packages: vec!["Alpha".to_string()], output: out_a.clone() },
        CpGroup { packages: vec!["Beta".to_string()],  output: out_b.clone() },
    ];
    cmd_cp(&input, &groups, None);

    assert_eq!(toplevel_package_names(&out_a), vec!["Alpha"]);
    assert_eq!(toplevel_package_names(&out_b), vec!["Beta"]);
}

#[test]
fn cmd_cp_rest_file_contains_unmatched_packages() {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "flat.arxml", FLAT_ARXML);
    let out_a = dir.path().join("a.arxml").to_str().unwrap().to_string();
    let rest  = dir.path().join("rest.arxml").to_str().unwrap().to_string();

    let groups = vec![CpGroup {
        packages: vec!["Alpha".to_string()],
        output: out_a.clone(),
    }];
    cmd_cp(&input, &groups, Some(&rest));

    // Alpha was extracted; Beta and Gamma should be in the rest file.
    let rest_names = toplevel_package_names(&rest);
    assert!(!rest_names.contains(&"Alpha".to_string()), "Alpha must not appear in rest");
    assert!(rest_names.contains(&"Beta".to_string()));
    assert!(rest_names.contains(&"Gamma".to_string()));
}

#[test]
fn cmd_cp_rest_file_is_complete_partition() {
    // Every top-level package must end up in exactly one output file.
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "flat.arxml", FLAT_ARXML);
    let out_a = dir.path().join("a.arxml").to_str().unwrap().to_string();
    let out_b = dir.path().join("b.arxml").to_str().unwrap().to_string();
    let rest  = dir.path().join("rest.arxml").to_str().unwrap().to_string();

    let groups = vec![
        CpGroup { packages: vec!["Alpha".to_string()], output: out_a.clone() },
        CpGroup { packages: vec!["Beta".to_string()],  output: out_b.clone() },
    ];
    cmd_cp(&input, &groups, Some(&rest));

    let mut all: Vec<String> = Vec::new();
    all.extend(toplevel_package_names(&out_a));
    all.extend(toplevel_package_names(&out_b));
    all.extend(toplevel_package_names(&rest));
    all.sort();

    assert_eq!(all, vec!["Alpha", "Beta", "Gamma"]);
}

#[test]
fn cmd_cp_preserves_nested_content() {
    // Copying a top-level package that contains sub-packages must preserve them.
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "nested.arxml", NESTED_ARXML);
    let output = dir.path().join("out.arxml").to_str().unwrap().to_string();

    let groups = vec![CpGroup {
        packages: vec!["Root".to_string()],
        output: output.clone(),
    }];
    cmd_cp(&input, &groups, None);

    // Sub-packages of Root must still be present.
    let names = ls_collect(&output, None, None, &[], &[]);
    assert!(names.contains(&"/Root/Components".to_string()));
    assert!(names.contains(&"/Root/Interfaces".to_string()));
}

// ---------------------------------------------------------------------------
// parse_ls_args
// ---------------------------------------------------------------------------

#[test]
fn parse_ls_args_file_only() {
    let args = vec![s("file.arxml")];
    let (file, filter, max_depth, excludes, type_filter) = parse_ls_args(&args);
    assert_eq!(file, "file.arxml");
    assert_eq!(filter, None);
    assert_eq!(max_depth, None);
    assert!(excludes.is_empty());
    assert!(type_filter.is_empty());
}

#[test]
fn parse_ls_args_absolute_file_path_is_not_mistaken_for_a_filter() {
    // Regression: an absolute file path starts with '/', exactly like a
    // filter path does — it must still be recognised as the file, not
    // swallowed as a (bogus) filter with no file left over.
    let args = vec![s("/home/user/data/model.arxml")];
    let (file, filter, _, _, _) = parse_ls_args(&args);
    assert_eq!(file, "/home/user/data/model.arxml");
    assert_eq!(filter, None);
}

#[test]
fn parse_ls_args_filter_then_absolute_file_path() {
    let args = vec![s("/Root/Components"), s("/home/user/data/model.arxml")];
    let (file, filter, _, _, _) = parse_ls_args(&args);
    assert_eq!(file, "/home/user/data/model.arxml");
    assert_eq!(filter, Some("/Root/Components".to_string()));
}

#[test]
fn parse_ls_args_flags_in_any_order_around_positionals() {
    let args = vec![
        s("-t"),
        s("AR-PACKAGE"),
        s("/Root/Components"),
        s("-d"),
        s("2"),
        s("-x"),
        s("Root/Dummy"),
        s("/home/user/data/model.arxml"),
    ];
    let (file, filter, max_depth, excludes, type_filter) = parse_ls_args(&args);
    assert_eq!(file, "/home/user/data/model.arxml");
    assert_eq!(filter, Some("/Root/Components".to_string()));
    assert_eq!(max_depth, Some(2));
    assert_eq!(excludes, vec!["Root/Dummy"]);
    assert_eq!(type_filter, vec!["AR-PACKAGE"]);
}

// ---------------------------------------------------------------------------
// parse_rm_args
// ---------------------------------------------------------------------------

#[test]
fn parse_rm_args_single_package() {
    let args = vec![s("/Alpha")];
    let pkgs = parse_rm_args(&args);
    assert_eq!(pkgs, vec!["Alpha"]);
}

#[test]
fn parse_rm_args_multiple_packages() {
    let args = vec![s("/Alpha"), s("/Beta")];
    let pkgs = parse_rm_args(&args);
    assert_eq!(pkgs, vec!["Alpha", "Beta"]);
}

#[test]
fn parse_rm_args_normalises_paths() {
    let args = vec![s("Root/Components"), s("/Root/Interfaces")];
    let pkgs = parse_rm_args(&args);
    assert_eq!(pkgs, vec!["Root/Components", "Root/Interfaces"]);
}

// ---------------------------------------------------------------------------
// cmd_rm
// ---------------------------------------------------------------------------

#[test]
fn cmd_rm_removes_single_package_in_place() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    cmd_rm(&path, &[s("Alpha")]);

    let names = toplevel_package_names(&path);
    assert!(!names.contains(&"Alpha".to_string()), "Alpha should have been removed");
    assert!(names.contains(&"Beta".to_string()));
    assert!(names.contains(&"Gamma".to_string()));
}

#[test]
fn cmd_rm_removes_multiple_packages_in_place() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    cmd_rm(&path, &[s("Alpha"), s("Beta")]);

    let names = toplevel_package_names(&path);
    assert!(!names.contains(&"Alpha".to_string()));
    assert!(!names.contains(&"Beta".to_string()));
    assert_eq!(names, vec!["Gamma"]);
}

#[test]
fn cmd_rm_result_is_valid_arxml() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    cmd_rm(&path, &[s("Beta")]);

    // ls_collect must parse the result without errors
    let names = toplevel_package_names(&path);
    assert_eq!(names, vec!["Alpha", "Gamma"]);
}

#[test]
fn cmd_rm_with_leading_slash_normalised() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "flat.arxml", FLAT_ARXML);

    // parse_rm_args normalises the leading slash before cmd_rm is called
    let pkgs = parse_rm_args(&[s("/Gamma")]);
    cmd_rm(&path, &pkgs);

    let names = toplevel_package_names(&path);
    assert!(!names.contains(&"Gamma".to_string()));
}

#[test]
fn cmd_rm_preserves_remaining_package_content() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    cmd_rm(&path, &[s("Types")]);

    let names = ls_collect(&path, None, None, &[], &[]);
    assert!(names.contains(&"/Root".to_string()));
    assert!(names.contains(&"/Root/Components".to_string()));
    assert!(names.contains(&"/Root/Interfaces".to_string()));
    assert!(!names.contains(&"/Types".to_string()));
}

// ---------------------------------------------------------------------------
// find_element_ranges
// ---------------------------------------------------------------------------

#[test]
fn find_element_ranges_finds_element_by_full_path() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let targets: HashSet<&str> = ["Root/Components/MyComponent"].iter().cloned().collect();
    let ranges = find_element_ranges(&path, &targets);

    assert_eq!(ranges.len(), 1);
    assert_eq!(ranges[0].path, "Root/Components/MyComponent");

    let raw = fs::read(&path).unwrap();
    let block = std::str::from_utf8(&raw[ranges[0].start as usize..ranges[0].end as usize]).unwrap();
    assert!(block.contains("MyComponent"), "block: {}", block);
    assert!(block.contains("APPLICATION-SW-COMPONENT-TYPE"), "block: {}", block);
}

#[test]
fn find_element_ranges_unknown_element_returns_empty() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let targets: HashSet<&str> = ["Root/Components/DoesNotExist"].iter().cloned().collect();
    let ranges = find_element_ranges(&path, &targets);
    assert!(ranges.is_empty());
}

// ---------------------------------------------------------------------------
// cmd_rm with elements
// ---------------------------------------------------------------------------

#[test]
fn cmd_rm_removes_element_from_package() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let pkgs = parse_rm_args(&[s("Root/Components/MyComponent")]);
    cmd_rm(&path, &pkgs);

    // Package must still exist
    let names = ls_collect(&path, None, None, &[], &[]);
    assert!(names.contains(&"/Root/Components".to_string()));

    // Element must be gone
    let elements = ls_collect(&path, Some("/Root/Components"), Some(1), &[], &[]);
    assert!(!elements.contains(&"/Root/Components/MyComponent".to_string()),
        "MyComponent should have been removed, got: {:?}", elements);
}

#[test]
fn cmd_rm_element_leaves_sibling_elements_intact() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    // Remove MyComponent from Components, MySRInterface in Interfaces must survive
    let pkgs = parse_rm_args(&[s("Root/Components/MyComponent")]);
    cmd_rm(&path, &pkgs);

    let elements = ls_collect(&path, Some("/Root/Interfaces"), Some(1), &[], &[]);
    assert!(elements.contains(&"/Root/Interfaces/MySRInterface".to_string()),
        "MySRInterface should still be present, got: {:?}", elements);
}

#[test]
fn cmd_rm_element_result_is_valid_arxml() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let pkgs = parse_rm_args(&[s("Root/Interfaces/MySRInterface")]);
    cmd_rm(&path, &pkgs);

    // ls_collect must be able to parse the result without errors
    let names = ls_collect(&path, None, None, &[], &[]);
    assert!(names.contains(&"/Root".to_string()));
    assert!(names.contains(&"/Root/Interfaces".to_string()));
}

// ---------------------------------------------------------------------------
// collect_all_paths / cmd_diff
// ---------------------------------------------------------------------------

/// FLAT_ARXML with only Alpha and Beta (Gamma removed) — used as "file B" in diff tests.
const FLAT_ARXML_AB: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Alpha</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Beta</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// NESTED_ARXML variant: Root/Components has an extra element NewComp, MySRInterface removed.
const NESTED_ARXML_MODIFIED: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Components</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>MyComponent</SHORT-NAME>
            </APPLICATION-SW-COMPONENT-TYPE>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>NewComp</SHORT-NAME>
            </APPLICATION-SW-COMPONENT-TYPE>
          </ELEMENTS>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>Interfaces</SHORT-NAME>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Types</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

#[test]
fn collect_all_paths_returns_packages_and_elements() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "nested.arxml", NESTED_ARXML);

    let paths = collect_all_paths(&path, None);
    assert!(paths.contains(&"/Root".to_string()));
    assert!(paths.contains(&"/Root/Components".to_string()));
    assert!(paths.contains(&"/Root/Components/MyComponent".to_string()));
    assert!(paths.contains(&"/Root/Interfaces/MySRInterface".to_string()));
    assert!(paths.contains(&"/Types".to_string()));
}

#[test]
fn cmd_diff_identical_files_returns_true() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML);
    let b = write_fixture(&dir, "b.arxml", FLAT_ARXML);

    assert!(cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_detects_removed_package() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML);   // Alpha, Beta, Gamma
    let b = write_fixture(&dir, "b.arxml", FLAT_ARXML_AB); // Alpha, Beta only

    assert!(!cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF), "files differ, should return false");
}

#[test]
fn cmd_diff_detects_added_package() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML_AB); // Alpha, Beta
    let b = write_fixture(&dir, "b.arxml", FLAT_ARXML);    // Alpha, Beta, Gamma

    assert!(!cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_detects_element_changes() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", NESTED_ARXML);
    let b = write_fixture(&dir, "b.arxml", NESTED_ARXML_MODIFIED);

    // MySRInterface removed, NewComp added — files differ
    assert!(!cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_order_independent() {
    // Same packages in different order must be considered identical.
    let reversed = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Gamma</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Beta</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Alpha</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML);
    let b = write_fixture(&dir, "b.arxml", reversed);

    assert!(cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF), "same packages in different order should be identical");
}

#[test]
fn cmd_diff_filter_limits_scope_to_subpackage() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", NESTED_ARXML);
    let b = write_fixture(&dir, "b.arxml", NESTED_ARXML_MODIFIED);

    // Without filter: differences exist (MySRInterface removed, NewComp added)
    assert!(!cmd_diff(&a, &b, None, &arx_utils::COLORS_OFF));

    // With filter /Root/Components: NewComp was added -> still differs
    assert!(!cmd_diff(&a, &b, Some("/Root/Components"), &arx_utils::COLORS_OFF));

    // With filter /Root/Interfaces: MySRInterface removed -> still differs
    assert!(!cmd_diff(&a, &b, Some("/Root/Interfaces"), &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_filter_ignores_differences_outside_scope() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", NESTED_ARXML);
    let b = write_fixture(&dir, "b.arxml", NESTED_ARXML_MODIFIED);

    // /Root/Components/MyComponent exists in both — within that scope no diff
    assert!(cmd_diff(&a, &b, Some("/Root/Components/MyComponent"), &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_filter_no_match_both_empty_is_identical() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML);
    let b = write_fixture(&dir, "b.arxml", FLAT_ARXML_AB);

    // /NonExistent matches nothing in either file -> both empty sets -> identical
    assert!(cmd_diff(&a, &b, Some("/NonExistent"), &arx_utils::COLORS_OFF));
}

// ---------------------------------------------------------------------------
// collect_element_fields / cmd_diff_extended
// ---------------------------------------------------------------------------

/// ARXML with elements that have CATEGORY and DESC fields — base version.
const ELEMENTS_ARXML_A: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Components</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>MyComp</SHORT-NAME>
              <CATEGORY>APPLICATION</CATEGORY>
              <DESC>Original description</DESC>
            </APPLICATION-SW-COMPONENT-TYPE>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

/// Same structure but CATEGORY changed, DESC removed, new field ADMIN-DATA added.
const ELEMENTS_ARXML_B: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Root</SHORT-NAME>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Components</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-SW-COMPONENT-TYPE>
              <SHORT-NAME>MyComp</SHORT-NAME>
              <CATEGORY>COMPOSITION</CATEGORY>
            </APPLICATION-SW-COMPONENT-TYPE>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

#[test]
fn collect_element_fields_returns_direct_child_tags() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "a.arxml", ELEMENTS_ARXML_A);

    let fields = collect_element_fields(&path, "Root/Components/MyComp");
    let map: std::collections::HashMap<_, _> = fields.into_iter().collect();

    assert_eq!(map.get("SHORT-NAME").map(|s| s.as_str()), Some("MyComp"));
    assert_eq!(map.get("CATEGORY").map(|s| s.as_str()), Some("APPLICATION"));
    assert_eq!(map.get("DESC").map(|s| s.as_str()), Some("Original description"));
}

#[test]
fn collect_element_fields_unknown_path_returns_empty() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "a.arxml", ELEMENTS_ARXML_A);

    let fields = collect_element_fields(&path, "Root/Components/DoesNotExist");
    assert!(fields.is_empty());
}

#[test]
fn cmd_diff_extended_identical_files_returns_true() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", ELEMENTS_ARXML_A);
    let b = write_fixture(&dir, "b.arxml", ELEMENTS_ARXML_A);

    assert!(cmd_diff_extended(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_extended_detects_changed_field() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", ELEMENTS_ARXML_A);
    let b = write_fixture(&dir, "b.arxml", ELEMENTS_ARXML_B);

    // CATEGORY changed, DESC removed -> differs
    assert!(!cmd_diff_extended(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn cmd_diff_extended_still_reports_added_removed_paths() {
    let dir = TempDir::new().unwrap();
    let a = write_fixture(&dir, "a.arxml", FLAT_ARXML);    // Alpha, Beta, Gamma
    let b = write_fixture(&dir, "b.arxml", FLAT_ARXML_AB); // Alpha, Beta only

    assert!(!cmd_diff_extended(&a, &b, None, &arx_utils::COLORS_OFF));
}

#[test]
fn collect_all_element_fields_returns_all_elements_in_one_pass() {
    let dir = TempDir::new().unwrap();
    let path = write_fixture(&dir, "a.arxml", ELEMENTS_ARXML_A);

    let all = collect_all_element_fields(&path);

    let fields = all.get("Root/Components/MyComp").expect("MyComp not found");
    assert_eq!(fields.get("SHORT-NAME").map(|s| s.as_str()), Some("MyComp"));
    assert_eq!(fields.get("CATEGORY").map(|s| s.as_str()), Some("APPLICATION"));
    assert_eq!(fields.get("DESC").map(|s| s.as_str()), Some("Original description"));
}




// ---------------------------------------------------------------------------
// cmd_sort
// ---------------------------------------------------------------------------

/// Unsorted packages and elements at several levels, with a comment that
/// belongs to one element, a nested (element-internal) ELEMENTS block whose
/// order must be preserved, and ELEMENTS placed before AR-PACKAGES.
const UNSORTED_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Zeta</SHORT-NAME>
      <ELEMENTS>
        <!-- about Two -->
        <SENDER-RECEIVER-INTERFACE>
          <SHORT-NAME>Two</SHORT-NAME>
        </SENDER-RECEIVER-INTERFACE>
        <APPLICATION-RECORD-DATA-TYPE>
          <SHORT-NAME>One</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>y</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>x</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
          </ELEMENTS>
        </APPLICATION-RECORD-DATA-TYPE>
      </ELEMENTS>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Sub2</SHORT-NAME>
          <ELEMENTS>
            <UNIT>
              <SHORT-NAME>b</SHORT-NAME>
            </UNIT>
            <UNIT>
              <SHORT-NAME>a</SHORT-NAME>
            </UNIT>
          </ELEMENTS>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>Sub1</SHORT-NAME>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Alpha</SHORT-NAME>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

const SORTED_ARXML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<AUTOSAR xmlns="http://autosar.org/schema/r4.0">
  <AR-PACKAGES>
    <AR-PACKAGE>
      <SHORT-NAME>Alpha</SHORT-NAME>
    </AR-PACKAGE>
    <AR-PACKAGE>
      <SHORT-NAME>Zeta</SHORT-NAME>
      <ELEMENTS>
        <APPLICATION-RECORD-DATA-TYPE>
          <SHORT-NAME>One</SHORT-NAME>
          <ELEMENTS>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>y</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
            <APPLICATION-RECORD-ELEMENT>
              <SHORT-NAME>x</SHORT-NAME>
            </APPLICATION-RECORD-ELEMENT>
          </ELEMENTS>
        </APPLICATION-RECORD-DATA-TYPE>
        <!-- about Two -->
        <SENDER-RECEIVER-INTERFACE>
          <SHORT-NAME>Two</SHORT-NAME>
        </SENDER-RECEIVER-INTERFACE>
      </ELEMENTS>
      <AR-PACKAGES>
        <AR-PACKAGE>
          <SHORT-NAME>Sub1</SHORT-NAME>
        </AR-PACKAGE>
        <AR-PACKAGE>
          <SHORT-NAME>Sub2</SHORT-NAME>
          <ELEMENTS>
            <UNIT>
              <SHORT-NAME>a</SHORT-NAME>
            </UNIT>
            <UNIT>
              <SHORT-NAME>b</SHORT-NAME>
            </UNIT>
          </ELEMENTS>
        </AR-PACKAGE>
      </AR-PACKAGES>
    </AR-PACKAGE>
  </AR-PACKAGES>
</AUTOSAR>
"#;

#[test]
fn parse_sort_args_file_with_optional_output() {
    assert_eq!(parse_sort_args(&[s("a.arxml")]), Some((s("a.arxml"), None)));
    assert_eq!(
        parse_sort_args(&[s("a.arxml"), s("-o"), s("b.arxml")]),
        Some((s("a.arxml"), Some(s("b.arxml"))))
    );
    assert_eq!(
        parse_sort_args(&[s("--output"), s("b.arxml"), s("a.arxml")]),
        Some((s("a.arxml"), Some(s("b.arxml"))))
    );
    assert_eq!(parse_sort_args(&[]), None);
    assert_eq!(parse_sort_args(&[s("a.arxml"), s("b.arxml")]), None);
    assert_eq!(parse_sort_args(&[s("a.arxml"), s("-o")]), None);
    assert_eq!(parse_sort_args(&[s("-o"), s("b.arxml")]), None);
    assert_eq!(parse_sort_args(&[s("--help")]), None);
}

/// Sorts `content` via `cmd_sort -o` and returns (input after, output).
fn sort_to_file(content: &str) -> (String, String) {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "in.arxml", content);
    let output = dir.path().join("out.arxml").to_str().unwrap().to_string();
    cmd_sort(&input, Some(&output));
    (fs::read_to_string(&input).unwrap(), fs::read_to_string(&output).unwrap())
}

#[test]
fn cmd_sort_sorts_packages_and_elements_at_every_level_byte_exact() {
    let (_, output) = sort_to_file(UNSORTED_ARXML);
    assert_eq!(output, SORTED_ARXML);
}

#[test]
fn cmd_sort_does_not_modify_the_input_file() {
    let (input, _) = sort_to_file(UNSORTED_ARXML);
    assert_eq!(input, UNSORTED_ARXML);
}

#[test]
fn cmd_sort_never_moves_anything_into_another_package() {
    let dir = TempDir::new().unwrap();
    let input = write_fixture(&dir, "in.arxml", UNSORTED_ARXML);
    let output = write_fixture(&dir, "out.arxml", "");
    cmd_sort(&input, Some(&output));

    let mut before = ls_collect(&input, None, None, &[], &[]);
    let after = ls_collect(&output, None, None, &[], &[]);
    assert_ne!(before, after);
    before.sort();
    let mut after_sorted = after.clone();
    after_sorted.sort();
    assert_eq!(before, after_sorted);
}

#[test]
fn cmd_sort_of_sorted_file_is_identical_copy() {
    let (_, output) = sort_to_file(SORTED_ARXML);
    assert_eq!(output, SORTED_ARXML);
}

#[test]
fn cmd_sort_handles_file_without_whitespace() {
    let (_, output) = sort_to_file(
        "<AUTOSAR><AR-PACKAGES><AR-PACKAGE><SHORT-NAME>B</SHORT-NAME><ELEMENTS><UNIT><SHORT-NAME>y</SHORT-NAME></UNIT><UNIT><SHORT-NAME>x</SHORT-NAME></UNIT></ELEMENTS></AR-PACKAGE><AR-PACKAGE><SHORT-NAME>A</SHORT-NAME></AR-PACKAGE></AR-PACKAGES></AUTOSAR>",
    );
    assert_eq!(
        output,
        "<AUTOSAR><AR-PACKAGES><AR-PACKAGE><SHORT-NAME>A</SHORT-NAME></AR-PACKAGE><AR-PACKAGE><SHORT-NAME>B</SHORT-NAME><ELEMENTS><UNIT><SHORT-NAME>x</SHORT-NAME></UNIT><UNIT><SHORT-NAME>y</SHORT-NAME></UNIT></ELEMENTS></AR-PACKAGE></AR-PACKAGES></AUTOSAR>"
    );
}
