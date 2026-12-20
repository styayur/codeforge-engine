#[test]
fn go_safe_fix_requires_standard_import_and_unshadowed_receiver() {
    use codeforge_engines::analyze_source;
    use codeforge_protocol::Language;
    use std::path::Path;
    for (imports, parameters, expected) in [
        ("import \"strings\"", "s string", true),
        ("import (\"strings\")", "s string", true),
        ("import strings \"example.com/notstd\"", "s string", false),
        ("import \"strings\"", "s string, strings Other", false),
        ("", "s string", false),
    ] {
        let src = format!(
            "package p\n{imports}\nfunc f({parameters}) bool {{ return strings.Index(s, \"a\") >= 0 }}\n"
        );
        let diagnostics = analyze_source("go-builtin", Language::Go, Path::new("a.go"), &src);
        let finding = diagnostics
            .iter()
            .find(|d| d.rule_id == "GO-PERFORMANCE-001")
            .unwrap();
        assert_eq!(finding.safe_fix_available, expected, "{src}");
        assert_eq!(finding.fixes[0].safe, expected);
    }
}

#[test]
fn equality_overloads_are_review_only_and_singletons_are_safe() {
    use codeforge_engines::analyze_source;
    use codeforge_protocol::Language;
    use std::path::Path;
    for (src, expected) in [
        ("x = None == None", true),
        ("x = False != None", true),
        ("x = proxy() == None", false),
        ("x = value != None", false),
    ] {
        let d = analyze_source("python-builtin", Language::Python, Path::new("a.py"), src);
        let f = d
            .iter()
            .find(|d| d.rule_id == "PY-CORRECTNESS-001")
            .unwrap();
        assert_eq!(f.safe_fix_available, expected, "{src}");
    }
    let d = analyze_source(
        "python-builtin",
        Language::Python,
        Path::new("a.py"),
        "try:\n    f()\nexcept:\n    pass\n",
    );
    assert!(d.iter().all(|f| !f.safe_fix_available));
}
