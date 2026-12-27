use super::*;
use std::os::unix::fs::symlink;

fn example() -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    crate::tests::init(dir.path())?;
    Ok(dir)
}

fn load(root: &Path, config: &str) -> Result<Project> {
    let file = root.join("profile.toml");
    fs::write(
        &file,
        format!("name = \"Studio\"\nroot = \"{}\"\n{config}", root.display()),
    )?;
    Project::load(&file)
}

#[test]
fn folders_and_minimal_profiles_open_without_a_catalog() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let folder = Project::folder(root)?;
    assert_eq!(folder.name(), root.file_name().unwrap().to_str().unwrap());
    assert_eq!(folder.id(), Project::root_id(&root.canonicalize()?));
    let minimal = load(root, "")?;
    assert_eq!(folder.id(), minimal.id());
    for project in [folder, minimal] {
        assert!(!project.show_components());
        assert_eq!(project.components().count(), 0);
        assert!(!project.is_available(0));
        let p = project.profile.unwrap();
        assert_eq!(p.ui.components_label, "Components");
        assert!(p.ui.chat_placeholder.is_empty() && p.ui.welcome.is_empty());
        assert!(p.read_inventory()?.is_empty());
        assert!(p.initial.is_empty());
    }
    assert!(Project::demo().show_components());
    Ok(())
}

#[test]
fn catalog_loading_is_independent_of_ui_visibility() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let hidden = load(root, r#"inventory="catalog.json""#)?;
    assert!(!hidden.show_components());
    assert_eq!(hidden.components().count(), 1);
    fs::write(root.join("catalog.json"), "[]")?;
    let project = load(
        root,
        r#"
inventory = "catalog.json"
initial = "deleted"
[ui]
components = true
components_label = "Patterns"
chat_placeholder = "Describe a change"
welcome = "What would you like to try?"
"#,
    )?;
    assert!(project.show_components());
    assert!(project.items.is_empty());
    let ui = project.profile.unwrap().ui;
    assert_eq!(ui.components_label, "Patterns");
    assert_eq!(ui.chat_placeholder, "Describe a change");
    assert_eq!(ui.welcome, "What would you like to try?");
    assert!(load(root, "[ui]\ncomponent = true").is_err());
    Ok(())
}

#[test]
fn refreshing_metadata_preserves_indices_and_restores_retired_items() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let mut project = load(root, r#"inventory="catalog.json""#)?;
    let catalog = project.profile.clone().unwrap();
    let path = root.join("catalog.json");
    let chat = project.push_chat(format!("@chat-{}", uuid::Uuid::new_v4()))?;
    let chat_item = project.items[chat].clone();
    assert_eq!(chat, 1);
    fs::write(
        &path,
        r#"[
        {"slug":"toggle","title":"Zone","group":"Inputs","description":"Updated"},
        {"slug":"bar","title":"alpha","group":"Widgets"}
    ]"#,
    )?;
    let fresh = catalog.read_inventory()?;
    assert_eq!(project.merge_inventory(fresh.clone()), [2]);
    assert_eq!(project.components().collect::<Vec<_>>(), [2, 0]);
    assert_eq!(project.items[0].description, "Updated");
    assert_eq!(project.items[0].group, "Inputs");
    assert_eq!(project.items[chat], chat_item);
    fs::write(&path, r#"[{"slug":"bar","title":"Bar","group":"Widgets"}]"#)?;
    assert!(
        project
            .merge_inventory(catalog.read_inventory()?)
            .is_empty()
    );
    assert_eq!(project.components().collect::<Vec<_>>(), [2]);
    assert!(!project.is_available(0));
    assert!(project.is_available(chat));
    assert_eq!(project.items[0].slug, "toggle");
    fs::write(&path, "[]")?;
    assert!(
        project
            .merge_inventory(catalog.read_inventory()?)
            .is_empty()
    );
    assert_eq!(project.components().count(), 0);
    assert!(!project.is_available(2));
    assert!(project.merge_inventory(fresh).is_empty());
    assert!(project.is_available(0) && project.is_available(2));
    assert_eq!(project.items.len(), 3);
    let mut renamed = vec![project.items[0].clone(), project.items[2].clone()];
    renamed[0].title = "aardvark".into();
    assert!(project.merge_inventory(renamed).is_empty());
    assert_eq!(project.components().collect::<Vec<_>>(), [0, 2]);
    Ok(())
}

#[test]
fn live_catalog_reads_literal_imports_and_rereads_declarations() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let registry = root.join("registry");
    fs::create_dir_all(registry.join("card"))?;
    fs::create_dir_all(registry.join("base"))?;
    let catalog = registry.join("catalog.ts");
    let card = registry.join("card/item.ts");
    fs::write(
        &catalog,
        r#"
        // import missing from "./missing/item.ts";
        import { base } from './base/item.ts'
        import {
            card
        } from "./card/item.ts";
        export const catalog = [base, card]
        throw new Error("Reading a catalog should never run code")
    "#,
    )?;
    fs::write(
        registry.join("base/item.ts"),
        "export const base = {layer: 'foundation'}",
    )?;
    let declaration = r#"export const card = {
        name: "card", title: "Card", tier: "free",
        description:
            'It\'s a "card"',
        layer: "component",
    };"#;
    fs::write(&card, declaration)?;
    let project = load(root, r#"inventory="registry/catalog.ts""#)?;
    let profile = project.profile.unwrap();
    assert_eq!(project.items.len(), 1);
    assert_eq!(project.items[0].description, "It's a \"card\"");
    assert_eq!(project.items[0].group, "Free");
    fs::write(
        &card,
        declaration
            .replace("Card", "Panel")
            .replace("free", "premium"),
    )?;
    let fresh = profile.read_inventory()?;
    assert_ne!(fresh, project.items);
    assert_eq!(fresh[0].title, "Panel");
    assert_eq!(fresh[0].group, "Pro");
    fs::write(&card, declaration.trim_end_matches("};"))?;
    assert!(profile.read_inventory().is_err());
    fs::write(&card, declaration.replace("\"Card\"", "computeTitle()"))?;
    assert!(profile.read_inventory().is_err());
    fs::remove_file(&card)?;
    assert!(profile.read_inventory().is_err());
    fs::write(root.join("other.ts"), declaration)?;
    symlink(root.join("other.ts"), &card)?;
    assert!(profile.read_inventory().is_err());
    fs::write(&catalog, "export const catalog = [")?;
    assert!(profile.read_inventory().is_err());
    fs::write(&catalog, "export const catalog = []")?;
    assert!(profile.read_inventory()?.is_empty());
    Ok(())
}

#[test]
fn root_catalog_allows_local_imports_but_rejects_replaced_directories() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    fs::create_dir(root.join("button"))?;
    fs::write(
        root.join("catalog.ts"),
        "import button from './button/item.ts'",
    )?;
    fs::write(
        root.join("button/item.ts"),
        "export const button = { name:'button', title:'Button', tier:'free', layer:'component' }",
    )?;
    let project = load(root, r#"inventory="./catalog.ts""#)?;
    assert_eq!(project.items[0].slug, "button");
    fs::rename(root.join("button"), root.join("renamed"))?;
    symlink("renamed", root.join("button"))?;
    assert!(project.profile.unwrap().read_inventory().is_err());
    assert!(load(root, r#"inventory="renamed/../catalog.json""#).is_err());
    Ok(())
}

#[test]
fn invalid_refresh_cannot_erase_the_last_good_catalog() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let p = load(root, r#"inventory="catalog.json""#)?;
    let path = root.join("catalog.json");
    let profile = p.profile.as_ref().unwrap();
    for invalid in [
        "[",
        r#"[{"slug":"@chat-1","title":"Fake","group":"G"}]"#,
        r#"[{"slug":"a","title":"  ","group":"G"}]"#,
        r#"[{"slug":"a","title":"A","group":"G"},{"slug":"a","title":"B","group":"G"}]"#,
    ] {
        fs::write(&path, invalid)?;
        assert!(profile.read_inventory().is_err());
    }
    fs::write(root.join("valid.json"), "[]")?;
    fs::remove_file(&path)?;
    symlink("valid.json", &path)?;
    assert!(profile.read_inventory().is_err());
    assert_eq!(p.components().collect::<Vec<_>>(), [0]);
    assert_eq!(p.items[0].slug, "toggle");
    Ok(())
}

#[test]
fn references_are_explicit_static_metadata_and_never_executed() -> Result<()> {
    let dir = example()?;
    let root = dir.path();
    let map = root.join("examples.ts");
    let profile = r#"
inventory = "catalog.json"
[references]
path = "examples.ts"
export = "links"
group = "Inputs"
object_provider = "Studio"
acronyms = ["api"]
rules = [{provider="Public", href="https://example.invalid/{path}"}]
"#;
    fs::write(
        &map,
        r#"
        const group = {toggle: {title: "Switch", href: "https://example.invalid/toggle"}};
        export const links = {...group};
        throw new Error("never execute");
    "#,
    )?;
    let project = load(root, profile)?;
    let item = &project.items[0];
    let link = item.reference.as_ref().unwrap();
    assert_eq!(link.provider, "Studio");
    assert_eq!(link.title, "Switch");
    assert_eq!(link.href, "https://example.invalid/toggle");
    assert!(!project.show_components());
    let configured = project.profile.unwrap();
    fs::write(
        &map,
        r#"export const links = {"toggle": "controls/api-editor"}"#,
    )?;
    let updated = configured.read_inventory()?.remove(0).reference.unwrap();
    assert_eq!(updated.provider, "Public");
    assert_eq!(updated.title, "API Editor");
    assert_eq!(updated.href, "https://example.invalid/controls/api-editor");
    for invalid in [
        r#"const links = { toggle: run() }"#,
        r#"const links = { ...links }"#,
        r#"const links = { toggle: "../private" }"#,
        r#"const links = { toggle: "a", toggle: "b" }"#,
        r#"const links = { toggle: { title: "Hidden", href:"file:///etc/profile" } }"#,
        r#"const links = {}"#,
        r#"const links = { toggle: "one", missing: "two" }"#,
    ] {
        fs::write(&map, invalid)?;
        assert!(configured.read_inventory().is_err(), "{invalid}");
    }
    fs::remove_file(&map)?;
    symlink("model.ts", &map)?;
    assert!(configured.read_inventory().is_err());
    let generic = load(root, r#"inventory="catalog.json""#)?;
    assert!(generic.items[0].reference.is_none());
    assert!(Project::folder(root)?.items.is_empty());
    Ok(())
}
