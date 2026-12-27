//! Mark uses the kit’s existing paths for its own Hugeicons Free glyphs.
//! Paths from @hugeicons/core-free-icons 4.5.1 retain their original 24px
//! view boxes with a 1.75px stroke for small desktop controls. Each SVG names
//! the original export. See assets/hugeicons/LICENSE.md for the MIT notice.
use gpui::{AssetSource, SharedString, assets::AllAssets};
use std::borrow::Cow;

pub struct MarkAssets;

const NOTICE: &str = "licenses/hugeicons.md";

macro_rules! hugeicons {
    ($($name:ident => $stem:literal,)+) => {
        fn glyph(path: &str) -> Option<&'static [u8]> {
            match path {
                $(
                    concat!("icons/", $stem, ".svg") => Some(include_bytes!(
                        concat!("../assets/hugeicons/", $stem, ".svg")
                    )),
                )+
                _ => None,
            }
        }

        #[cfg(test)]
        const OVERRIDES: &[gpui::assets::IconName] = &[$(gpui::assets::IconName::$name,)+];
    };
}

hugeicons! {
    Activity => "activity",
    Archive => "archive",
    ArrowDown => "arrow-down",
    ArrowUp => "arrow-up",
    ArrowUpRight => "arrow-up-right",
    Bot => "bot",
    Box => "box",
    Brain => "brain",
    ChartNoAxesColumn => "chart-no-axes-column",
    Check => "check",
    ChevronDown => "chevron-down",
    ChevronLeft => "chevron-left",
    ChevronRight => "chevron-right",
    ChevronsDownUp => "chevrons-down-up",
    ChevronsUp => "chevrons-up",
    ChevronsUpDown => "chevrons-up-down",
    ChevronUp => "chevron-up",
    CircleAlert => "circle-alert",
    CircleCheck => "circle-check",
    CircleEllipsis => "circle-ellipsis",
    CircleX => "circle-x",
    Clock => "clock",
    Columns2 => "columns-2",
    Component => "component",
    Copy => "copy",
    Ellipsis => "ellipsis",
    Eye => "eye",
    FileCode => "file-code",
    FileDiff => "file-diff",
    FilePen => "file-pen",
    Folder => "folder",
    FolderCode => "folder-code",
    FolderGit2 => "folder-git-2",
    FolderPlus => "folder-plus",
    Gauge => "gauge",
    GitBranch => "git-branch",
    GitCommitHorizontal => "git-commit-horizontal",
    GitFork => "git-fork",
    Image => "image",
    Layers => "layers",
    ListChecks => "list-checks",
    ListFilter => "list-filter",
    MessageSquare => "message-square",
    MessageSquareText => "message-square-text",
    NotebookPen => "notebook-pen",
    PanelLeft => "panel-left",
    Pencil => "pencil",
    Pin => "pin",
    Plus => "plus",
    RefreshCw => "refresh-cw",
    RotateCcw => "rotate-ccw",
    Search => "search",
    ShieldCheck => "shield-check",
    Square => "square",
    SquarePen => "square-pen",
    Terminal => "terminal",
    Undo2 => "undo-2",
    Wrench => "wrench",
    X => "x",
}

impl AssetSource for MarkAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if path == NOTICE {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../assets/hugeicons/LICENSE.md"
            ))));
        }
        if let Some(bytes) = glyph(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        AllAssets.load(path)
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        // All replacements use paths already present in the kit catalog.
        let mut paths = AllAssets.list(path)?;
        if NOTICE.starts_with(path) {
            paths.push(NOTICE.into());
        }
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{SvgRenderer, assets::IconName};
    use std::sync::Arc;

    #[test]
    fn hugeicons_cover_the_named_paths_and_rasterize_as_alpha_masks() {
        let renderer = SvgRenderer::new(Arc::new(MarkAssets));
        let paths = MarkAssets.list("icons/").unwrap();
        for &name in OVERRIDES {
            let path = name.path();
            assert!(paths.contains(&path), "{path}");
            let bytes = MarkAssets.load(&path).unwrap().unwrap();
            assert_eq!(Some(bytes.as_ref()), glyph(&path), "{path}");
            assert_ne!(bytes, AllAssets.load(&path).unwrap().unwrap(), "{path}");
            let frame = renderer.render_single_frame(&bytes, 14. / 24.).unwrap();
            let pixels = frame.as_bytes(0).unwrap();
            let mut alpha = pixels.as_chunks::<4>().0.iter().map(|p| p[3]);
            assert!(alpha.clone().any(|a| a > 80), "empty icon {path}");
            assert!(alpha.any(|a| a == 0), "opaque background {path}");
        }
    }

    #[test]
    fn other_kit_assets_still_resolve() {
        assert!(
            MarkAssets
                .list("licenses/")
                .unwrap()
                .contains(&NOTICE.into())
        );
        assert!(MarkAssets.load(NOTICE).unwrap().is_some());
        let path = IconName::AArrowDown.path();
        assert!(glyph(&path).is_none());
        assert_eq!(
            MarkAssets.load(&path).unwrap(),
            AllAssets.load(&path).unwrap()
        );
    }
}
