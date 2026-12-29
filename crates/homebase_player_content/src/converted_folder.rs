//! Where a checkout's converted files are.

use std::path::{Path, PathBuf};

/// The asset source the converted files are read from.
pub const CONVERTED_SOURCE: &str = "converted";

/// Where the converters write a project's files: beside it, never inside it.
#[must_use]
pub fn converted_folder(project: &Path) -> PathBuf {
    let mut name = project.as_os_str().to_owned();
    name.push(".converted");
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::converted_folder;

    #[test]
    fn converted_files_sit_beside_the_project() {
        assert_eq!(
            converted_folder(Path::new("assets/bistro")),
            Path::new("assets/bistro.converted")
        );
    }
}
