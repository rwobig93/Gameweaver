//! Items rendered by the placeholder engine go through the format engine unchanged.

use gw_gamedef::formats::{self, Mode};
use gw_gamedef::{
    ConfigItem, ContentType, PlaceholderValues, Resource, ResourceType, Template, render_resource,
};

fn resource(content: ContentType, items: Vec<ConfigItem>) -> Resource {
    Resource {
        key: "cfg".to_owned(),
        kind: ResourceType::ConfigFile,
        content,
        path_windows: None,
        path_linux: Some("cfg".to_owned()),
        load_existing: true,
        restart_required: false,
        items,
    }
}

fn config_item(path: &str, category: &str, key: &str, value: &str) -> ConfigItem {
    ConfigItem {
        path: path.to_owned(),
        category: category.to_owned(),
        key: key.to_owned(),
        value: Template::parse(value).unwrap(),
        duplicate_key: false,
        friendly_name: None,
        omit_when_empty: false,
    }
}

fn values() -> PlaceholderValues {
    PlaceholderValues::new()
        .with_server_name("Fish & \"Chips\" <1>")
        .with_max_players(16)
}

#[test]
fn xml_json_and_ini_values_survive_rendering_and_merging() {
    let xml = resource(
        ContentType::Xml,
        vec![
            config_item("s/name", "", "", "{{gw.server_name}}"),
            config_item("s[@max]", "", "", "{{gw.max_players}}"),
        ],
    );
    let rendered = render_resource(&xml, &values()).unwrap();
    let out = formats::apply(ContentType::Xml, Some("<s/>"), &rendered, Mode::Merge).unwrap();
    assert_eq!(
        out,
        "<s max=\"16\"><name>Fish &amp; &quot;Chips&quot; &lt;1&gt;</name></s>"
    );

    let json = resource(
        ContentType::Json,
        vec![
            config_item("/name", "", "", "\"{{gw.server_name}}\""),
            config_item("/max", "", "", "{{gw.max_players}}"),
        ],
    );
    let rendered = render_resource(&json, &values()).unwrap();
    let out = formats::apply(ContentType::Json, None, &rendered, Mode::Merge).unwrap();
    assert_eq!(
        out,
        "{\n  \"name\": \"Fish & \\\"Chips\\\" <1>\",\n  \"max\": 16\n}\n"
    );

    let ini = resource(
        ContentType::Ini,
        vec![config_item("", "S", "Name", "{{gw.server_name}}")],
    );
    let rendered = render_resource(&ini, &values()).unwrap();
    let out = formats::apply(ContentType::Ini, None, &rendered, Mode::Merge).unwrap();
    assert_eq!(out, "[S]\nName=Fish & \"Chips\" <1>\n");
}

#[test]
fn rendering_does_not_change_the_resource() {
    let res = resource(
        ContentType::Raw,
        vec![config_item("line:1", "", "", "{{gw.server_name}}")],
    );
    let before = res.clone();
    let _ = render_resource(&res, &values()).unwrap();
    let _ = render_resource(&res, &values()).unwrap();
    assert_eq!(res, before);
}
