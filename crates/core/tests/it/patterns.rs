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
#[case::unclosed("(a || b")]
#[case::unknown_selector("owner:acme")]
#[case::trailing_token("a b")]
fn rejects_invalid_target_expressions(#[case] expr_src: &str) {
    let err = TargetExpr::parse(expr_src).expect_err("invalid expression rejected");
    assert_eq!(
        err.code(),
        "soro.core.invalid_expression",
        "invalid expression code"
    );
}
