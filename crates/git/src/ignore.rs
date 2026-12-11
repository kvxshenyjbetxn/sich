use std::collections::HashSet;

use crate::{GitError, Repo};

impl Repo {
    /// The subset of `rel_paths` that Git ignores, exactly as passed in.
    ///
    /// Paths are relative to the repository root with forward slashes; directories carry a
    /// trailing `/` so that patterns like `target/` match them. Tracked files are never reported.
    pub fn ignored_paths(&self, rel_paths: &[String]) -> Result<HashSet<String>, GitError> {
        if rel_paths.is_empty() {
            return Ok(HashSet::new());
        }
        let mut input = Vec::new();
        for path in rel_paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        match self.read_stdin(&["--no-literal-pathspecs", "check-ignore", "-z", "--stdin"], &input) {
            Ok(output) => Ok(output
                .split(|&b| b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).into_owned())
                .collect()),
            // Exit code 1 ("nothing is ignored") is the only failure that prints nothing to stderr.
            Err(GitError::Failed(message)) if message.starts_with("git check-ignore failed") => {
                Ok(HashSet::new())
            }
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::runner::test_repo::TestRepo;

    fn paths(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn set(items: &[&str]) -> std::collections::HashSet<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn ignored_file_is_reported() {
        let repo = TestRepo::new();
        repo.file(".gitignore", "*.log\n");
        repo.file("a.log", "x");
        repo.file("a.txt", "x");
        let got = repo.open().ignored_paths(&paths(&["a.log", "a.txt"])).unwrap();
        assert_eq!(got, set(&["a.log"]));
    }

    #[test]
    fn ignored_dir_needs_the_trailing_slash() {
        let repo = TestRepo::new();
        repo.file(".gitignore", "target/\n");
        std::fs::create_dir(repo.dir.join("target")).unwrap();
        std::fs::create_dir(repo.dir.join("src")).unwrap();
        let got = repo.open().ignored_paths(&paths(&["target/", "src/"])).unwrap();
        assert_eq!(got, set(&["target/"]));
    }

    #[test]
    fn nothing_ignored_is_an_empty_set() {
        let repo = TestRepo::new();
        repo.file("a.txt", "x");
        let got = repo.open().ignored_paths(&paths(&["a.txt", "b.txt"])).unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn tracked_file_matching_a_pattern_is_not_reported() {
        let repo = TestRepo::new();
        repo.file("kept.log", "x");
        repo.file("other.log", "x");
        repo.commit("add logs");
        repo.file(".gitignore", "*.log\n");
        repo.git(&["rm", "--cached", "-q", "other.log"]);
        let got = repo.open().ignored_paths(&paths(&["kept.log", "other.log"])).unwrap();
        assert_eq!(got, set(&["other.log"]));
    }

    #[test]
    fn nested_paths_are_matched() {
        let repo = TestRepo::new();
        repo.file(".gitignore", "*.tmp\n");
        std::fs::create_dir(repo.dir.join("sub")).unwrap();
        std::fs::write(repo.dir.join("sub").join("x.tmp"), "x").unwrap();
        std::fs::write(repo.dir.join("sub").join("y.txt"), "x").unwrap();
        let got = repo.open().ignored_paths(&paths(&["sub/x.tmp", "sub/y.txt"])).unwrap();
        assert_eq!(got, set(&["sub/x.tmp"]));
    }

    #[test]
    fn empty_input_is_empty_output() {
        let repo = TestRepo::new();
        assert!(repo.open().ignored_paths(&[]).unwrap().is_empty());
    }
}
