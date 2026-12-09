pub mod inline {
    pub mod child {}
}

pub mod nested;

#[path = "alternate/implementation.rs"]
pub mod renamed;

#[cfg(feature = "extra")]
pub mod optional {
    pub mod leaf {}
}

#[cfg(feature = "extra")]
pub mod disabled_file;

#[cfg(not(feature = "extra"))]
pub mod default_branch {}
