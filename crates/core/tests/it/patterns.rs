//! Tests for mirror name templates, globs, and target rules.

use rstest::rstest;
use soro_core::{GlobMatcher, MirrorNameContext, MirrorNameTemplate, TargetExpr, TargetSubject};

#[rstest]
#[case::prefix("hub.{name}", "hub.demo")]
#[case::owner_repo("{owner}-{repo}", "acme-demo-repo")]
#[case::group_catalog("{catalog}.{group}.{name}", "workspace.core.demo")]
fn expands_mirror_name_templates(#[case] pattern: &str, #[case] expected: &str) {
    let tpl = MirrorNameTemplate::parse(pattern).expect("valid pattern");
    let ctx = MirrorNameContext::builder()
        .name("demo")
        .repo("demo-repo")
        .owner("acme")
        .group("core")
        .catalog("workspace")
        .build();
    let expanded = tpl.expand(&ctx).expect("template expands");
    assert_eq!(expanded, expected, "expanded mirror name matches");
}

#[rstest]
#[case::empty("")]
#[case::unclosed("hub.{name")]
#[case::stray_close("hub.name}")]
#[case::unknown_var("hub.{bogus}")]
fn rejects_invalid_mirror_name_templates(#[case] pattern: &str) {
    let err = MirrorNameTemplate::parse(pattern).expect_err("invalid pattern rejected");
    assert_eq!(
        err.code(),
        "soro.core.invalid_pattern",
        "invalid pattern code"
    );
}

#[rstest]
#[case::default_branch("main", true)]
#[case::nested_release("release/v1/rc1", true)]
#[case::excluded_draft("release/draft-1", false)]
#[case::unmatched_feature("feature/login", false)]
fn glob_matcher_expands_default_and_handles_negation(
    #[case] candidate: &str,
    #[case] expected: bool,
) {
    let matcher =
        GlobMatcher::compile(["$default", "release/**", "!release/draft-*"], Some("main"))
            .expect("globs compile");
    assert_eq!(
        matcher.is_match(candidate),
        expected,
        "glob match result for {candidate}"
    );
}

#[rstest]
#[case::precedence("(kernel || packages) && !archived", true)]
#[case::negated_tag("!rust", false)]
#[case::group_selector("group:core && path:repos/*", true)]
#[case::name_selector("name:demo* && tag:kernel", true)]
#[case::negated_char_class("name:[!a]*", true)]
#[case::false_branch("packages || archived", false)]
fn evaluates_target_expressions(#[case] expr_src: &str, #[case] expected: bool) {
    let expr = TargetExpr::parse(expr_src).expect("expression parses");
    let tags = vec!["kernel".to_owned(), "rust".to_owned()];
    let subject = TargetSubject {
        name: "demo-app",
        path: "repos/demo-app",
        group: Some("core"),
        tags: &tags,
    };
    assert_eq!(
        expr.matches(&subject),
        expected,
        "expression match for {expr_src}"
    );
}

#[rstest]
#[case::empty("")]
#[case::single_amp("a & b")]
#[case::single_pipe("a | b")]
#[case::unclosed("(a || b")]
#[case::unknown_selector("owner:acme")]
#[case::empty_selector("tag:")]
#[case::trailing_token("a b")]
#[case::dangling_not("!")]
#[case::unexpected_and("&& a")]
#[case::unexpected_rparen(")")]
#[case::missing_operator_before_not("kernel!archived")]
fn rejects_invalid_target_expressions(#[case] expr_src: &str) {
    let err = TargetExpr::parse(expr_src).expect_err("invalid expression rejected");
    assert_eq!(
        err.code(),
        "soro.core.invalid_expression",
        "invalid expression code"
    );
}

#[rstest]
fn rejects_deeply_nested_expressions_and_bad_globs() {
    let deep_parens = format!("{}a{}", "(".repeat(80), ")".repeat(80));
    let paren_err = TargetExpr::parse(&deep_parens).expect_err("deep parens rejected");
    assert_eq!(
        paren_err.code(),
        "soro.core.invalid_expression",
        "deep parens error code"
    );

    let deep_not = format!("{}a", "!".repeat(80));
    let not_err = TargetExpr::parse(&deep_not).expect_err("deep negation rejected");
    assert_eq!(
        not_err.code(),
        "soro.core.invalid_expression",
        "deep not error code"
    );

    let wide_chain = vec!["a"; 300].join(" && ");
    let wide_err = TargetExpr::parse(&wide_chain).expect_err("oversize expression rejected");
    assert_eq!(
        wide_err.code(),
        "soro.core.invalid_expression",
        "oversize expression error code"
    );

    let bad_glob = TargetExpr::parse("name:[unclosed").expect_err("bad glob rejected");
    assert_eq!(
        bad_glob.code(),
        "soro.core.invalid_glob",
        "invalid glob code"
    );

    let empty_glob = GlobMatcher::compile([""], None).expect_err("empty glob rejected");
    assert_eq!(
        empty_glob.code(),
        "soro.core.invalid_glob",
        "empty glob error code"
    );
}

#[rstest]
fn glob_matcher_escapes_default_branch_and_matches_slash_tags() {
    let literal_default =
        GlobMatcher::compile(["$default"], Some("release{1}")).expect("escaped default compiles");
    assert!(
        literal_default.is_match("release{1}"),
        "escaped default matches literal braces"
    );
    assert!(
        !literal_default.is_match("release1"),
        "escaped default does not treat braces as alternation"
    );

    let default_tags = GlobMatcher::compile(["**"], None).expect("default tag glob compiles");
    assert!(
        default_tags.is_match("pkg/v1.0.0"),
        "default ** tag filter matches slash-containing tags"
    );
    assert!(
        default_tags.is_match("v1.0.0"),
        "default ** tag filter matches flat tags"
    );

    let no_group_tpl = MirrorNameTemplate::parse("{group}.{name}").expect("template parses");
    assert_eq!(no_group_tpl.as_str(), "{group}.{name}", "raw accessor");
    let ctx = MirrorNameContext::builder()
        .name("demo")
        .repo("demo")
        .owner("acme")
        .catalog("ws")
        .build();
    let group_err = no_group_tpl.expand(&ctx).expect_err("missing group fails");
    assert_eq!(
        group_err.code(),
        "soro.core.invalid_pattern",
        "missing group pattern code"
    );
}
