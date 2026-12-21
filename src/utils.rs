use crate::parser::{PermGlob, PermKind};

pub trait ResultExt<T> {
	fn into_ok_or_err(self) -> T;
}

impl<T> ResultExt<T> for Result<T, T> {
	fn into_ok_or_err(self) -> T {
		let (Ok(i) | Err(i)) = self; i
	}
}

// pub trait OptionExt<T> {
// 	fn try_insert(&mut self, other: T) -> Result<(), &T>;
// }

// impl<T> OptionExt<T> for Option<T> {
// 	fn try_insert(&mut self, other: T) -> Result<(), &T> {
// 		match self {
// 			Some(value) => Err(value),
// 			None => {
// 				let _ = self.insert(other);
// 				Ok(())
// 			},
// 		}
// 	}
// }

pub fn json_err(message: impl ToString) -> serde_json::Value {
	serde_json::json!({ "error": message.to_string() })
}

pub fn default_dot() -> std::path::PathBuf {
	std::path::PathBuf::from(".")
}

// TODO both WalkBuilder and IncrementalIgnore probably block the thread with file reading operations
// this is the main reason I want to try to refactor things so
#[derive(Debug)]
pub struct PathEnv {
	read_ignore: ignore::IncrementalIgnore,
	write_ignore: ignore::IncrementalIgnore,
}

impl PathEnv {
	pub fn new(cur: impl AsRef<std::path::Path>, allow: Vec<PermGlob>, deny: Vec<PermGlob>) -> anyhow::Result<PathEnv> {
		// TODO this almost certainly blocks the thread, so it would probably be a good idea to tokio task or something?
		// it might not matter in this context...
		// TODO actually getting cur
		let mut read_walk_builder = ignore::WalkBuilder::new(&cur);
		read_walk_builder.standard_filters(false);
		read_walk_builder.git_ignore(true);
		// this is an actual clone:
		// https://docs.rs/ignore/latest/src/ignore/walk.rs.html#509
		let mut write_walk_builder = read_walk_builder.clone();

		if !allow.is_empty() || !deny.is_empty() {
			let (read_allow, write_allow): (Vec<_>, Vec<_>) = allow.into_iter().partition(|perm_glob| perm_glob.kind == PermKind::Read);
			let (read_deny, write_deny): (Vec<_>, Vec<_>) = deny.into_iter().partition(|perm_glob| perm_glob.kind == PermKind::Read);

			let mut read_rules = vec![];
			let mut write_rules = vec![];
			let mut read_overrides_tempfile = tempfile::NamedTempFile::with_prefix(".blunderbuss.read.")?;
			let mut write_overrides_tempfile = tempfile::NamedTempFile::with_prefix(".blunderbuss.write.")?;

			// whatever rules go last win, so deny rules go last
			if !write_allow.is_empty() {
				write_rules.extend(write_allow.into_iter().map(|perm_glob| format!("!{}", perm_glob.glob)));
			}
			if !write_deny.is_empty() {
				write_rules.extend(write_deny.into_iter().map(|perm_glob| format!("{}", perm_glob.glob)));
			}
			if !read_allow.is_empty() {
				read_rules.extend(read_allow.into_iter().map(|perm_glob| format!("!{}", perm_glob.glob)));
			}
			if !read_deny.is_empty() {
				read_rules.extend(read_deny.into_iter().map(|perm_glob| format!("{}", perm_glob.glob)));
			}

			use std::io::Write;
			read_overrides_tempfile.write_all(read_rules.join("\n").as_bytes())?;
			read_walk_builder.add_custom_ignore_filename(read_overrides_tempfile.path());
			write_overrides_tempfile.write_all(write_rules.join("\n").as_bytes())?;
			write_walk_builder.add_custom_ignore_filename(write_overrides_tempfile.path());
		}

		let mut read_matchers = read_walk_builder.build_matchers();
		if read_matchers.len() != 1 {
			return Err(anyhow::anyhow!("read not only exactly 1 matcher?"));
		}
		let mut write_matchers = write_walk_builder.build_matchers();
		if write_matchers.len() != 1 {
			return Err(anyhow::anyhow!("write not only exactly 1 matcher?"));
		}
		let read_ignore = read_matchers.pop().unwrap();
		let write_ignore = write_matchers.pop().unwrap();

		Ok(PathEnv { read_ignore, write_ignore })
	}

	// TODO the various matching calls also likely block the thread
	fn path_is_allowed(&mut self, path: &std::path::Path, perm_kind: PermKind, is_dir: bool) -> Result<(), String> {
		match perm_kind {
			// yes write implies yes read, but yes read doesn't imply yes write
			// to allow read, we only need to allow read, it doesn't matter if write is disallowed
			PermKind::Read => {
				// TODO test this
				let path = self.read_ignore.normalize(path)
					.ok_or_else(|| format!("path {} isn't relative to the current working dir", path.display()))?;

				let read_match = self.read_ignore.matched(&path, is_dir);
				(!read_match.is_ignore()).ok_or_else(|| format!("file {} is off limits", path.display()))?;

				let write_match = self.write_ignore.matched(&path, is_dir);
				(!write_match.is_ignore()).ok_or_else(|| format!("file {} is off limits", path.display()))
			},
			// to allow write, we need to both be allowed at the read level and write
			PermKind::Write => {
				let path = self.write_ignore.normalize(path)
					.ok_or_else(|| format!("path {} isn't relative to the current working dir", path.display()))?;

				let write_match = self.write_ignore.matched(&path, is_dir);
				(!write_match.is_ignore()).ok_or_else(|| format!("file {} is off limits", path.display()))
			},
		}
	}

	// TODO this could still be a good idea, since it is simpler and returns a reference from the original
	// fn demand_path_is_relative<'p>(&self, path: &'p std::path::Path) -> Result<&'p std::path::Path, String> {
	// 	if !path.has_root() {
	// 		return
	// 			if !path.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
	// 				Err(format!("path must be relative and simple: {}", path.display()))
	// 			}
	// 			else { Ok(path) }
	// 	}

	// 	path.strip_prefix(&self.cur)
	// 		.map_err(|e| format!("path isn't a child of the current working directory {}: {e}", path.display()))
	// }

	pub fn file_is_allowed(&mut self, path: &std::path::Path, perm_kind: PermKind) -> Result<(), String> {
		self.path_is_allowed(path, perm_kind, false)
	}

	pub fn dir_is_allowed(&mut self, path: &std::path::Path, perm_kind: PermKind) -> Result<(), String> {
		self.path_is_allowed(path, perm_kind, true)
	}
}


#[cfg(test)]
mod tests {
	use super::*;
	use std::io::Write;
	use PermKind::*;

	fn gl(kind: PermKind, glob: impl AsRef<str>) -> PermGlob {
		PermGlob { kind, glob: glob.as_ref().to_string() }
	}
	fn file_yes(path_env: &mut PathEnv, path: impl AsRef<std::path::Path>, perm_kind: PermKind) -> Result<(), String> {
		path_env.file_is_allowed(path.as_ref(), perm_kind)
	}
	fn dir_yes(path_env: &mut PathEnv, path: impl AsRef<std::path::Path>, perm_kind: PermKind) -> Result<(), String> {
		path_env.dir_is_allowed(path.as_ref(), perm_kind)
	}

	#[test]
	fn test_overall() -> anyhow::Result<()> {
		let d = tempfile::TempDir::with_prefix("blunderbuss.test")?;
		let mut f = std::fs::File::create(d.path().join(".gitignore"))?;
		f.write_all(["node_modules", "/dist", "*.env", "!example.env"].join("\n").as_bytes())?;

		let allow = vec![gl(Write, "report.local.md"), gl(Read, "local.dev.env")];
		let deny = vec![gl(Write, "/tests/")];
		let mut path_env = PathEnv::new(d.path(), allow, deny)?;

		assert!(file_yes(&mut path_env, "src/main.rs", Read).is_ok());

		Ok(())
	}
	// #[test]
	// fn test_allow_write_implies_allow_read() -> anyhow::Result<()> {
	// 	Ok(())
	// }
	// #[test]
	// fn test_deny_read_implies_deny_write() -> anyhow::Result<()> {
	// 	Ok(())
	// }
	// #[test]
	// fn test_allow_read_not_implies_allow_write() -> anyhow::Result<()> {
	// 	Ok(())
	// }
	// #[test]
	// fn test_deny_write_not_implies_deny_read() -> anyhow::Result<()> {
	// 	Ok(())
	// }

	// #[test]
	// fn test_conflicting_deny_wins() -> anyhow::Result<()> {
	// 	Ok(())
	// }

	// #[test]
	// fn test_deny_always_outside() -> anyhow::Result<()> {
	// 	Ok(())
	// }
	// #[test]
	// fn test_reassuring_nested_files_and_dir_rules() -> anyhow::Result<()> {
	// 	Ok(())
	// }
	// #[test]
	// fn test_reassuring_nested_rule_files() -> anyhow::Result<()> {
	// 	Ok(())
	// }

	// #[test]
	// fn test_file_is_allowed_yes() {
	// 	let mut path_env = PathEnv::new(".", vec![], vec![]).unwrap();
	// 	let mut file_yes = |p| path_env.file_is_allowed(p, PermKind::Read);
	// 	let mut dir_yes = |p| path_env.dir_is_allowed(p, PermKind::Read);

	// 	assert!(file_yes(std::path::Path::new("Cargo.toml")).is_ok());
	// 	assert!(dir_yes(std::path::Path::new("./src/main.rs")).is_ok());
	// 	assert!(file_yes(std::path::Path::new("src/main.rs")).is_ok());
	// 	assert!(dir_yes(std::path::Path::new("src/./stuff/./hello")).is_ok());

	// 	assert!(file_yes(std::path::Path::new("/home/blaine/lab/blunderbuss/src/main.rs")).is_ok());

	// 	assert!(file_yes(std::path::Path::new("something/cool/that/i/do/data.json")).is_ok());
	// }

	// #[test]
	// fn test_file_is_allowed_no() {
	// 	let path_env = PathEnv::new().unwrap();
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("dev.local.sh")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("secret.local.env")).is_err());

	// 	assert!(path_env.file_is_allowed(std::path::Path::new("target")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("target/release")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("target/release/blunderbuss")).is_err());
	// }

	// #[test]
	// fn test_file_is_allowed_outside() {
	// 	let path_env = PathEnv::new().unwrap();
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("../../not/where/we/are")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("../../not/where/we/are.json")).is_err());

	// 	assert!(path_env.file_is_allowed(std::path::Path::new("/home/blunderbuss/not/where/we/are")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("/home/blunderbuss/not/where/we/are.json")).is_err());
	// }

	// #[test]
	// fn test_dir_is_allowed_yes() {
	// 	let path_env = PathEnv::new().unwrap();
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new(".")).is_ok());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("./src")).is_ok());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("src/./stuff/./hello")).is_ok());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("src")).is_ok());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("something/cool/that/i/do/data")).is_ok());

	// 	assert!(path_env.file_is_allowed(std::path::Path::new("/home/blaine/lab/blunderbuss/src")).is_ok());

	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("Cargo.toml")).is_ok());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("src/main.rs")).is_ok());
	// }

	// #[test]
	// fn test_dir_is_allowed_no() {
	// 	let path_env = PathEnv::new().unwrap();
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("db.local.data")).is_err());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("target")).is_err());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("target/release")).is_err());

	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("dev.local.sh")).is_err());
	// 	assert!(path_env.dir_is_allowed(std::path::Path::new("secret.local.env")).is_err());
	// }

	// #[test]
	// fn test_dir_is_allowed_outside() {
	// 	let path_env = PathEnv::new().unwrap();
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("../../not/where/we/are")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("../../not/where/we/are.json")).is_err());

	// 	assert!(path_env.file_is_allowed(std::path::Path::new("/home/blunderbuss/not/where/we/are")).is_err());
	// 	assert!(path_env.file_is_allowed(std::path::Path::new("/home/blunderbuss/not/where/we/are.json")).is_err());
	// }
}


pub trait OutputExt {
	fn demand_status_success(self, ctx: &str) -> anyhow::Result<std::process::Output>;
}

impl OutputExt for std::process::Output {
	fn demand_status_success(self, ctx: &str) -> anyhow::Result<std::process::Output> {
		if !self.status.success() {
			let stdout = String::from_utf8_lossy(&self.stdout);
			let stderr = String::from_utf8_lossy(&self.stderr);
			return Err(anyhow::anyhow!("{ctx}\nstdout:\n{stdout}\n\nstderr:\n{stderr}"))
		}
		Ok(self)
	}
}


pub struct StrCursor<'a> {
	rest: &'a str,
}

impl<'a> StrCursor<'a> {
	pub fn new(input: &'a str) -> Self {
		Self { rest: input }
	}

	pub fn remaining(&self) -> &'a str {
		self.rest
	}
	pub fn into_remaining(self) -> &'a str {
		self.rest
	}

	pub fn advance_to(&mut self, target: &str) -> Option<&'a str> {
		let idx = self.rest.find(target)?;
		let (skipped, remaining) = self.rest.split_at(idx);
		self.rest = remaining;
		Some(skipped)
	}

	pub fn advance_past(&mut self, target: &str) -> Option<&'a str> {
		let idx = self.rest.find(target)?;
		let skipped = &self.rest[..idx + target.len()];
		self.rest = &self.rest[idx + target.len()..];
		Some(skipped)
	}
}

#[test]
fn test_str_cursor() {
	let mut cursor = StrCursor::new("aaa bbb aaa ccc");
	assert_eq!(cursor.remaining(), "aaa bbb aaa ccc");

	assert_eq!(cursor.advance_to("").unwrap(), "");
	assert_eq!(cursor.remaining(), "aaa bbb aaa ccc");

	assert_eq!(cursor.advance_past("").unwrap(), "");
	assert_eq!(cursor.remaining(), "aaa bbb aaa ccc");

	assert!(cursor.advance_to("nope").is_none());

	assert_eq!(cursor.advance_to("bbb").unwrap(), "aaa ");
	assert_eq!(cursor.remaining(), "bbb aaa ccc");

	assert!(cursor.advance_past("blah").is_none());

	assert_eq!(cursor.advance_past("aaa").unwrap(), "bbb aaa");
	assert_eq!(cursor.remaining(), " ccc");

	let mut cursor = StrCursor::new("aaa bbb aaa ccc");
	assert_eq!(cursor.advance_past("ccc").unwrap(), "aaa bbb aaa ccc");
	assert_eq!(cursor.remaining(), "");
}
