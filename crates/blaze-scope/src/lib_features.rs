//! Library feature scanning over scope's crate-indexed source texts and cfg.

pub use blaze_lib_features::{
    FeatureCfg, FeatureSources, Jump, Listed, MOST_DEPTH, MOST_FILES, STABILITY, Scalar, ScanError,
    Vector,
};

/// Accumulates features while preserving the crate-indexed scanning API.
#[derive(Default)]
pub struct LibFeatures<'t>(blaze_lib_features::LibFeatures<'t>);

impl<'t> LibFeatures<'t> {
    pub fn new() -> Self {
        Self(blaze_lib_features::LibFeatures::new())
    }

    /// Scan one crate from borrowed inputs, using `J` to cross comments and strings.
    pub fn scan_with<J: Jump, T: FeatureSources<'t> + ?Sized, C: FeatureCfg + ?Sized>(
        &mut self,
        texts: &T,
        root: &str,
        cfg: &C,
    ) -> Result<(), ScanError> {
        self.0.scan_with::<J, T, C>(texts, root, cfg)
    }

    /// The sorted lists so far, with names borrowed from the sources.
    pub fn listed(&self) -> Listed<'t> {
        self.0.listed()
    }
}

mod scope_adapter {
    use super::{FeatureCfg, FeatureSources, Jump, LibFeatures, ScanError, Vector};
    use crate::resolve::SourceTexts;
    use crate::task::Cfg;

    struct CrateTexts<'s, T: ?Sized> {
        texts: &'s T,
        krate: usize,
    }

    impl<'t, T: SourceTexts<'t> + ?Sized> FeatureSources<'t> for CrateTexts<'_, T> {
        fn read(&self, path: &str) -> Option<&'t str> {
            self.texts.read(self.krate, path)
        }
    }

    impl FeatureCfg for Cfg<'_> {
        fn eval(&self, predicate: &str) -> Option<bool> {
            Cfg::eval(self, predicate)
        }
    }

    impl<'t> LibFeatures<'t> {
        /// Read the crate at `krate` from its root under the selected configuration.
        pub fn scan<T: SourceTexts<'t> + ?Sized>(
            &mut self,
            texts: &T,
            krate: usize,
            root: &str,
            cfg: &Cfg<'_>,
        ) -> Result<(), ScanError> {
            self.scan_by::<Vector, T>(texts, krate, root, cfg)
        }

        /// [`LibFeatures::scan`] crossing comments and strings by `J`.
        pub fn scan_by<J: Jump, T: SourceTexts<'t> + ?Sized>(
            &mut self,
            texts: &T,
            krate: usize,
            root: &str,
            cfg: &Cfg<'_>,
        ) -> Result<(), ScanError> {
            self.scan_with::<J, _, _>(&CrateTexts { texts, krate }, root, cfg)
        }
    }
}

#[cfg(test)]
mod tests;
