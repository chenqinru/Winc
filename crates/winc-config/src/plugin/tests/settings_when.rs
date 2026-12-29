//! 设置项的显示条件：读取本插件设置，检查引用的设置与取值。

use super::super::*;

fn manifest(settings: &str) -> String {
    format!(
        r#"{{"id":"acme.fim","name":"FIM","version":"1.0.0","winc":">=0.2.0",
        "contributes":{{"settings":[{settings}]}}}}"#
    )
}

#[test]
fn invalid_setting_when_conditions_drop_only_the_affected_setting() {
    let text = manifest(
        r#"
        {"key":"provider","title":"Provider","type":"choice",
         "options":["local","remote"],"default":"local"},
        {"key":"token","title":"Token","type":"secret"},
        {"key":"features","title":"Features","type":"flags",
         "options":["a","b"],"default":["a"]},
        {"key":"unknown","title":"Unknown","type":"string","default":"",
         "when":{"settings":{"missing":["x"]}}},
        {"key":"secretRef","title":"Secret ref","type":"string","default":"",
         "when":{"settings":{"token":["x"]}}},
        {"key":"flagsRef","title":"Flags ref","type":"string","default":"",
         "when":{"settings":{"features":["a"]}}},
        {"key":"badValue","title":"Bad value","type":"string","default":"",
         "when":{"settings":{"provider":["other"]}}},
        {"key":"selfRef","title":"Self ref","type":"bool","default":false,
         "when":{"settings":{"selfRef":true}}}
        "#,
    );
    let plugin = Plugin::parse(&text, "0.2.500").unwrap();
    let keys: Vec<_> = plugin
        .settings
        .iter()
        .map(|setting| setting.key.as_str())
        .collect();
    assert_eq!(keys, ["provider", "token", "features"]);
    assert!(
        plugin
            .problems
            .iter()
            .any(|problem| problem.contains("missing")),
        "{:?}",
        plugin.problems
    );
}

#[test]
fn in_scope_is_a_boolean_condition_for_menus_and_dialog_rows() {
    let manifest = r#"{
        "id":"acme.paths", "name":"Paths", "version":"1.0.0", "winc":">=0.2.0",
        "contributes":{
            "settings":[{"key":"note","title":"Note","type":"string","default":""}],
            "menus":[{"command":"selectAll","where":["editor"],"when":{"inScope":VALUE}}],
            "dialogs":[{"id":"settings","title":"Settings","fields":[
                {"key":"note","when":{"inScope":VALUE}}
            ]}]
        }
    }"#;
    let read = |value| Plugin::parse(&manifest.replace("VALUE", value), "0.4.0").unwrap();
    let inside = read("true");
    let outside = read("false");
    for (plugin, expected) in [(&inside, true), (&outside, false)] {
        assert!(plugin.problems.is_empty(), "{:?}", plugin.problems);
        assert_eq!(plugin.menus[0].when.in_scope, Some(expected));
        assert_eq!(plugin.dialogs[0].fields[0].when().in_scope, Some(expected));
    }
    let inside = &inside.menus[0].when;
    let outside = &outside.menus[0].when;
    assert!(inside.excludes(outside) && outside.excludes(inside));
    assert!(!inside.excludes(&When::default()));
    for value in [r#""true""#, "[true]", "1", "null"] {
        let plugin = read(value);
        assert!(
            plugin.menus.is_empty() && plugin.dialogs.is_empty(),
            "{value}"
        );
        assert_eq!(plugin.problems.len(), 2, "{:?}", plugin.problems);
        assert!(
            plugin
                .problems
                .iter()
                .all(|problem| problem.contains("inScope"))
        );
    }
}
