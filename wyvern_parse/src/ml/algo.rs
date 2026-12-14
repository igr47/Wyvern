//! Algorithm registry: the single source of truth for every model family.
//!
//! * The parser asks it "does this algorithm exist, which family is it, are these
//!   hyper-parameter names valid?" so typos fail at *parse time* with a hint.
//! * The executor asks it which backend crate to dispatch to.
//! * Adding an algorithm = one row in `ALGOS`. Grammar, lexer and AST never change.

/// What an algorithm does. Decides which clauses are legal (e.g. `TARGET` is
/// required for `Supervised` and forbidden for everything else).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Family {
    Supervised,
    Clustering,
    Anomaly,
    Reduction, // PCA, ICA, random projection...
}

impl Family {
    pub fn from_name(s: &str) -> Option<Family> {
        Some(match s.to_ascii_lowercase().as_str() {
            "supervised" | "predictive" => Family::Supervised,
            "clustering" | "cluster" | "unsupervised" => Family::Clustering,
            "anomaly" | "anomalies" | "outlier" => Family::Anomaly,
            "reduction" | "reducer" | "embedding" => Family::Reduction,
            _ => return None,
        })
    }
    pub fn is_supervised(self) -> bool { self == Family::Supervised }
}

/// Which crate runs it. `Custom` = no ready-made implementation in linfa /
/// lightgbm, the executor must provide one (kept explicit so it is never a surprise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    /// pure Rust, no hyper-parameter tuning (`budget`); the default supervised learner
    Perpetual,
    LightGbm,
    Linfa,
    Custom,
}

#[derive(Debug, Clone, Copy)]
pub struct AlgoInfo {
    pub id: Algorithm,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub family: Family,
    pub backend: Backend,
    /// Accepted keys of `WITH (...)`. Empty slice = "do not validate".
    pub params: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Algorithm {
    // supervised
    Perpetual,
    LightGbm,
    // clustering
    KMeans,
    Dbscan,
    Optics,
    GaussianMixture,
    Hierarchical,
    // anomaly
    IsolationForest,
    LocalOutlierFactor,
    OneClassSvm,
    ZScore,
    // reduction
    Pca,
    FastIca,
    RandomProjection,
}

const LGBM_PARAMS: &[&str] = &[
    "objective", "boosting", "num_iterations", "learning_rate", "num_leaves", "max_depth",
    "min_data_in_leaf", "min_child_samples", "min_sum_hessian_in_leaf", "min_gain_to_split",
    "feature_fraction", "colsample_bytree", "bagging_fraction", "bagging_freq", "lambda_l1",
    "lambda_l2", "alpha", "max_bin", "min_data_in_bin", "extra_trees", "top_rate", "other_rate",
    "drop_rate", "skip_drop", "max_drop", "scale_pos_weight", "is_unbalance", "num_class",
    "metric", "seed", "verbosity",
];

const PERPETUAL_PARAMS: &[&str] =
    &["budget", "max_bin", "iteration_limit", "timeout", "stopping_rounds", "memory_limit"];

pub static ALGOS: &[AlgoInfo] = &[
    AlgoInfo { id: Algorithm::Perpetual, name: "perpetual", aliases: &["perpetual_booster", "auto_gbm"],
        family: Family::Supervised, backend: Backend::Perpetual, params: PERPETUAL_PARAMS },
    AlgoInfo { id: Algorithm::LightGbm, name: "lightgbm", aliases: &["lgbm", "gbdt", "gbm"],
        family: Family::Supervised, backend: Backend::LightGbm, params: LGBM_PARAMS },
    AlgoInfo { id: Algorithm::KMeans, name: "kmeans", aliases: &["k_means", "k-means"],
        family: Family::Clustering, backend: Backend::Linfa,
        params: &["k", "n_clusters", "num_clusters", "max_iterations", "tolerance", "n_runs", "init",
                  "auto_k", "max_k", "seed"] },
    AlgoInfo { id: Algorithm::Dbscan, name: "dbscan", aliases: &[],
        family: Family::Clustering, backend: Backend::Linfa,
        params: &["eps", "tolerance", "min_points", "min_samples", "metric"] },
    AlgoInfo { id: Algorithm::Optics, name: "optics", aliases: &[],
        family: Family::Clustering, backend: Backend::Linfa,
        params: &["eps", "tolerance", "min_points", "min_samples"] },
    AlgoInfo { id: Algorithm::GaussianMixture, name: "gmm", aliases: &["gaussian_mixture", "gaussian"],
        family: Family::Clustering, backend: Backend::Linfa,
        params: &["k", "n_clusters", "num_clusters", "max_iterations", "tolerance", "n_runs",
                  "covariance", "reg_covariance", "seed"] },
    AlgoInfo { id: Algorithm::Hierarchical, name: "hierarchical", aliases: &["agglomerative"],
        family: Family::Clustering, backend: Backend::Linfa,
        params: &["k", "n_clusters", "num_clusters", "linkage", "threshold"] },
    AlgoInfo { id: Algorithm::IsolationForest, name: "isolation_forest", aliases: &["iforest"],
        family: Family::Anomaly, backend: Backend::Custom,
        params: &["trees", "n_estimators", "sample_size", "max_depth", "contamination", "seed"] },
    AlgoInfo { id: Algorithm::LocalOutlierFactor, name: "lof", aliases: &["local_outlier_factor"],
        family: Family::Anomaly, backend: Backend::Custom,
        params: &["k", "neighbors", "metric", "contamination"] },
    AlgoInfo { id: Algorithm::OneClassSvm, name: "one_class_svm", aliases: &["ocsvm", "oneclass_svm"],
        family: Family::Anomaly, backend: Backend::Linfa,
        params: &["nu", "kernel", "gamma", "tolerance", "contamination"] },
    AlgoInfo { id: Algorithm::ZScore, name: "zscore", aliases: &["z_score", "mad"],
        family: Family::Anomaly, backend: Backend::Custom,
        params: &["threshold", "robust", "contamination"] },
    AlgoInfo { id: Algorithm::Pca, name: "pca", aliases: &[],
        family: Family::Reduction, backend: Backend::Linfa,
        params: &["components", "n_components", "variance", "whiten"] },
    AlgoInfo { id: Algorithm::FastIca, name: "fastica", aliases: &["ica"],
        family: Family::Reduction, backend: Backend::Linfa,
        params: &["components", "n_components", "max_iterations", "tolerance", "seed"] },
    AlgoInfo { id: Algorithm::RandomProjection, name: "random_projection", aliases: &["rp"],
        family: Family::Reduction, backend: Backend::Linfa,
        params: &["components", "n_components", "seed"] },
];

impl Algorithm {
    /// Case-insensitive lookup by name or alias.
    pub fn lookup(name: &str) -> Option<&'static AlgoInfo> {
        ALGOS.iter().find(|a| {
            a.name.eq_ignore_ascii_case(name) || a.aliases.iter().any(|x| x.eq_ignore_ascii_case(name))
        })
    }
    pub fn from_name(name: &str) -> Option<Algorithm> { Self::lookup(name).map(|a| a.id) }
    pub fn info(self) -> &'static AlgoInfo {
        ALGOS.iter().find(|a| a.id == self).expect("every Algorithm has a registry row")
    }
    pub fn family(self) -> Family { self.info().family }
    pub fn name(self) -> &'static str { self.info().name }

    /// All algorithm names of a family (for "did you mean" / error messages).
    pub fn names_in(family: Option<Family>) -> impl Iterator<Item = &'static str> {
        ALGOS.iter().filter(move |a| family.map_or(true, |f| a.family == f)).map(|a| a.name)
    }

    /// Validates one hyper-parameter key; the error carries a suggestion.
    pub fn check_param(self, key: &str) -> Result<(), String> {
        let info = self.info();
        if info.params.is_empty() || info.params.iter().any(|p| p.eq_ignore_ascii_case(key)) {
            return Ok(());
        }
        Err(match closest(key, info.params) {
            Some(s) => format!("unknown parameter `{key}` for {} (did you mean `{s}`?)", info.name),
            None => format!("unknown parameter `{key}` for {}", info.name),
        })
    }
}

/// Smallest edit-distance candidate (<= 2), for typo hints.
pub fn closest<'s>(word: &str, candidates: &[&'s str]) -> Option<&'s str> {
    let w = word.to_ascii_lowercase();
    candidates
        .iter()
        .map(|c| (edit_distance(&w, c), *c))
        .filter(|(d, _)| *d <= 2)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut cur = vec![i; b.len() + 1];
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        prev = cur;
    }
    prev[b.len()]
}

