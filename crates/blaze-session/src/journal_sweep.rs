//! Full filesystem sweep accounting. Journal replay was removed with the bstd filesystem.

use core::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SweepCounts {
    pub(crate) statted: u32,
    pub(crate) leaves: u32,
    pub(crate) looks: crate::sweep::LookCounts,
    pub(crate) wall_ns: u64,
    pub(crate) status: Option<crate::engine_script_reads::StatusCounts>,
}

impl SweepCounts {
    pub(crate) fn direct(
        statted: u32,
        leaves: u32,
        looks: crate::sweep::LookCounts,
        wall_ns: u64,
    ) -> Self {
        Self { statted, leaves, looks, wall_ns, status: None }
    }
}

impl fmt::Display for SweepCounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "sweep: statted {} of {} files (full filesystem scan); looks: {} path(s) in {} batch(es), {} folder(s) listed and {} name(s) stamped, {} row(s) proved; the follow {:.2} ms",
            self.statted,
            self.leaves,
            self.looks.asked,
            self.looks.batches,
            self.looks.listed,
            self.looks.stamped,
            self.looks.proved,
            crate::metric(self.wall_ns) / 1e6,
        )?;
        match &self.status {
            Some(status) => write!(f, "\nsweep: {status}"),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn cargos_tag_moves_the_root_listing_and_only_a_tagged_target_is_dropped() {
        use crate::sweep::{Follow, FromMeta, Leaves, Plant, Rows, read_listing};
        let temp = tempfile::tempdir_in(std::env::current_dir().expect("cwd")).expect("checkout");
        let root = temp.path();
        let target = root.join("target");
        std::fs::create_dir_all(&target).expect("target");
        std::fs::write(target.join("gen.rs"), b"pub fn generated() {}").expect("source");
        let stamps = FromMeta { swept_at_ns: u64::MAX };
        let mut rows = Rows::new();
        read_listing(root, &stamps, "", &mut rows).expect("root listing");
        let original = Leaves::bytes(&rows).expect("seal");
        let (last, _) = Leaves::of(&original).expect("parse");
        let follow =
            || Follow { stamps, plant: Plant::None }.follow(root, None, &last).expect("sweep");
        assert!(!follow().layout_moved);
        std::fs::write(
            target.join("CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55\n",
        )
        .expect("cargo tag");
        assert!(follow().layout_moved, "a tagged target disappears from the root listing");
        std::fs::write(target.join("debug"), b"build output").expect("build output");
        let mut tagged = Rows::new();
        read_listing(root, &stamps, "", &mut tagged).expect("tagged listing");
        let bytes = Leaves::bytes(&tagged).expect("seal tagged");
        let (tagged, _) = Leaves::of(&bytes).expect("parse tagged");
        let after_build = Follow { stamps, plant: Plant::None }
            .follow(root, None, &tagged)
            .expect("follow tagged");
        assert!(
            !after_build.layout_moved,
            "build output under a tagged target must not move layout"
        );
    }

    #[test]
    fn the_sweep_line_says_by_events_or_full_and_why() {
        let counts = super::SweepCounts::direct(3, 3, crate::sweep::LookCounts::default(), 0);
        let line = counts.to_string();
        assert!(line.contains("statted 3 of 3 files (full filesystem scan)"));
        assert!(!line.contains("by events"));
    }
}
