use std::{collections::HashMap};

use crate::{JsonResult, utils::{self, PathEnv, ResultExt}, parser::PermKind};

pub async fn run_tool(
	tool_call: &genai::chat::ToolCall,
	check_command: Option<&str>,
	shell_tools: &HashMap<String, ShellTool>,
	path_env: &mut utils::PathEnv,
) -> serde_json::Value {
	let raw_args = tool_call.fn_arguments.clone();

	match tool_call.fn_name.as_str() {
		"grep" => {
			run_serde_tool(
				raw_args, path_env, run_grep,
				|a| print!("grep(dir={}, pattern={})", a.dir.display(), a.pattern),
			).await
		},
		"read_file" => {
			run_serde_tool(
				raw_args, path_env, run_read_file,
				|a| print!("read_file(file={})", a.file.display()),
			).await
		},
		"write_file" => {
			run_serde_tool(
				raw_args, path_env, run_write_file,
				|a| print!("write_file(file={}, contents(len)={})", a.file.display(), a.contents.len()),
			).await
		},
		"replace_span" => {
			run_serde_tool(
				raw_args, path_env, run_replace_span,
				|a| print!("replace_span(file={}, prev_span(len)={}, next_span(len)={})", a.file.display(), a.prev_span.len(), a.next_span.len()),
			).await
		},
		"replace_section" => {
			run_serde_tool(
				raw_args, path_env, run_replace_section,
				|a| print!("replace_section(file={}, begin_anchor(len)={}, replacement_text(len)={}, end_anchor(len)={})", a.file.display(), a.begin_anchor.len(), a.replacement_text.len(), a.end_anchor.len()),
			).await
		},
		shell_tool if shell_tools.contains_key(shell_tool) => {
			let shell_tool = shell_tools.get(shell_tool).unwrap();
			run_serde_tool(
				raw_args, path_env, |_, a| run_general_shell(shell_tool, a),
				|a| print!("(shell tool) {} {} {}", shell_tool.first, shell_tool.rest.join(" "), a.suffix.as_deref().unwrap_or("")),
			).await
		},
		"check_command" if check_command.is_some() => {
			let check_command = check_command.unwrap();
			print!("(check_command) `{check_command}`");
			run_check_command(check_command).await
				.inspect(|_| println!(" ✔️")).inspect_err(|_| println!(" ✖️"))
				.map_err(utils::json_err)
				.into_ok_or_err()
		},
		unknown_tool => serde_json::json!({ "error": format!("unknown tool: {unknown_tool}") }),
	}
}

async fn run_serde_tool<'e, T: for<'a> serde::Deserialize<'a>, O: Future<Output=JsonResult>>(
	raw_args: serde_json::Value, path_env: &'e mut utils::PathEnv,
	run_fn: impl FnOnce(&'e mut PathEnv, T) -> O, inspect_fn: impl Fn(&'_ T) -> (),
) -> serde_json::Value {
	use async_result_ext::AsyncResultExt;
	serde_json::from_value::<T>(raw_args).map_err(utils::json_err)
		.inspect(inspect_fn)
		.async_map(async |a|
			run_fn(path_env, a).await
			.inspect(|_| println!(" ✔️")).inspect_err(|_| println!(" ✖️"))
			.map_err(utils::json_err).into_ok_or_err()
		).await
		.into_ok_or_err()
}

#[derive(Debug, serde::Deserialize)]
struct ShellCommandArgs {
	suffix: Option<String>,
}

#[derive(Debug)]
pub struct ShellTool {
	first: String,
	rest: Vec<String>,
}

impl ShellTool {
	fn from_vec(shell_split: Vec<String>) -> Option<ShellTool> {
		let mut iter = shell_split.into_iter();
		let first = iter.next()?;
		let rest = iter.collect();
		Some(ShellTool { first, rest })
	}
}

pub fn tool_general_shell(shell_prefix: String) -> Result<((String, ShellTool), genai::chat::Tool), String> {
	let shell_prefix_split = shlex::split(&shell_prefix)
		.ok_or_else(|| format!("{shell_prefix} isn't valid, it couldn't be split by shlex"))?;
	let shell_tool = ShellTool::from_vec(shell_prefix_split)
		.ok_or_else(|| format!("{shell_prefix} is empty after splitting"))?;

	let re = regex::Regex::new(r"[^a-zA-Z0-9_-]+").unwrap();
	let tool_name = re.replace_all(&shell_prefix, "_").into_owned();

	let tool = genai::chat::Tool::new(&tool_name)
		.with_description(format!("run the {shell_prefix} shell command, with possible extra arguments/text appended"))
		.with_schema(serde_json::json!({
			"type": "object",
			"properties": {
				"suffix": {
					"type": "string",
					"description": format!("the extra arguments/text to append to {shell_prefix}. this will be separated from the prefix by a space"),
				 }
			},
		}));

	Ok(((tool_name, shell_tool), tool))
}
async fn run_general_shell(shell_tool: &ShellTool, ShellCommandArgs { suffix }: ShellCommandArgs) -> JsonResult {
	let mut cmd = tokio::process::Command::new(&shell_tool.first);
	cmd.args(&shell_tool.rest);

	if let Some(suffix) = &suffix {
		let command_split = shlex::split(suffix)
			.ok_or_else(|| format!("{suffix} isn't valid, it couldn't be split by shlex"))?;

		cmd.args(command_split);
	}

	let make_full_command = || format!("{} {} {}", shell_tool.first, shell_tool.rest.join(" "), suffix.as_deref().unwrap_or(""));

	let output = cmd.output().await.map_err(|e| {
		let full_command = make_full_command();
		format!("wasn't able to call {full_command}: {e}")
	})?;
	if !output.status.success() {
		let stdout = String::from_utf8_lossy(&output.stdout);
		let stderr = String::from_utf8_lossy(&output.stderr);
		let full_command = make_full_command();
		Err(format!("the command {full_command} failed.\nstdout:\n{stdout}\n\n\nstderr:\n{stderr}"))
	}
	else { Ok(serde_json::json!(String::from_utf8_lossy(&output.stdout))) }
}

pub fn tool_check_command(check_command: &str) -> genai::chat::Tool {
	genai::chat::Tool::new("check_command")
		.with_description(format!("run the {check_command} command that the user specified must pass before this task is complete"))
		// .with_schema(json!({
		// 	"type": "object",
		// 	"properties": {},
		// }))
}
async fn run_check_command(check_command: &str) -> JsonResult {
	let output = tokio::process::Command::new("sh").arg("-c").arg(check_command)
		.output().await
		.map_err(|e| format!("wasn't able to call sh -c '{check_command}': {e}"))?;

	if !output.status.success() {
		let stdout = String::from_utf8_lossy(&output.stdout);
		let stderr = String::from_utf8_lossy(&output.stderr);
		Err(format!("the check command {check_command} failed.\nstdout:\n{stdout}\n\n\nstderr:\n{stderr}"))
	}
	else { Ok(serde_json::json!("check_command successful")) }
}

fn remove_schema_title(schema: &mut serde_json::Value) -> Option<()> {
	schema.as_object_mut()?.remove("title");
	Some(())
}

// #[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
// struct Tree {
// 	#[serde(default = "default_dot")]
// 	dir: String,
// }
// pub fn tool_tree() -> genai::chat::Tool {
// 	let schema = schemars::schema_for!(Tree).to_value();

// 	genai::chat::Tool::new("tree").with_schema(schema)
// }
// use ignore::WalkBuilder;
// for result in WalkBuilder::new("./").hidden(false).build() {
// 	println!("{:?}", result);
// }

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct GrepArgs {
	#[serde(default = "utils::default_dot")]
	/// the dir to grep through, defaults to `.`
	dir: std::path::PathBuf,
	/// the pattern to grep for
	pattern: String,
}
pub fn tool_grep() -> genai::chat::Tool {
	let mut schema = schemars::schema_for!(GrepArgs).to_value();
	remove_schema_title(&mut schema);

	genai::chat::Tool::new("grep")
		.with_description("grep recursively through `dir` to find `pattern`, using ripgrep")
		.with_schema(schema)
}
// TODO refactor to use the grep crate, thereby making blunderbuss have no external shell dependencies,
// and allowing fine grained permissioning that can't be overridden by the llm
async fn run_grep(path_env: &mut utils::PathEnv, GrepArgs { dir, pattern }: GrepArgs) -> JsonResult {
	// this dir check is just to shortcircuit a command that clearly isn't allowed,
	// rather than return no results or something
	path_env.dir_is_allowed(&dir, PermKind::Read)?;

	const MAX_MATCHES: usize = 200;
	let output = tokio::process::Command::new("rg")
		.args(["--line-number", "--no-heading", "--color", "never", "--max-count", "200", "--", &pattern])
		.arg(&dir.as_os_str())
		.output()
		.await.map_err(|e| format!("failed to call rg with {} {}: {e}", &pattern, &dir.display()))?;

	// rg/grep exits with status 1 when there are simply no matches
	if output.status.code() == Some(1) {
		return Err(format!("no matches found for {} {}", &pattern, &dir.display()))
	}

	if !output.status.success() {
		let stderr = String::from_utf8_lossy(&output.stderr);
		let stdout = String::from_utf8_lossy(&output.stdout);
		return Err(format!("rg failed with status {}:\nstderr:\n{stderr}\nstdout:\n{stdout}", output.status))
	}

	let stdout = String::from_utf8_lossy(&output.stdout);
	let matches: Vec<serde_json::Value> = stdout
		.lines()
		.take(MAX_MATCHES)
		.filter_map(parse_grep_line)
		.collect();

	return Ok(serde_json::json!({ "matches": matches }))
}
fn parse_grep_line(line: &str) -> Option<serde_json::Value> {
	let mut parts = line.splitn(3, ':');
	let path = parts.next()?;
	let line = parts.next()?.parse::<usize>().ok()?;
	let text = parts.next().unwrap_or("").trim();

	Some(serde_json::json!({ "path": path, "line": line, "text": text }))
}


#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ReadFileArgs {
	/// the path of the file to read
	file: std::path::PathBuf,
	// /// an optional chunk of text from which to begin reading the file, only to conserve space if deemed necessary
	// /// must match uniquely
	// starting_from: Option<String>,
	// /// an optional chunk of text at which to end reading the file, only to conserve space if deemed necessary
	// /// must match uniquely
	// ending_at: Option<String>,
}
pub fn tool_read_file() -> genai::chat::Tool {
	let mut schema = schemars::schema_for!(ReadFileArgs).to_value();
	remove_schema_title(&mut schema);

	genai::chat::Tool::new("read_file")
		.with_description("read the contents of `file`")
		// maybe using `starting_from` or `ending_at` to limit how much is read
		.with_schema(schema)
}
async fn run_read_file(path_env: &mut utils::PathEnv, ReadFileArgs { file }: ReadFileArgs) -> JsonResult {
	path_env.file_is_allowed(&file, PermKind::Read)?;

	let contents = tokio::fs::read_to_string(&file)
		.await.map_err(|e| format!("unable to read file {}: {e}", file.display()))?;

	Ok(serde_json::json!(contents))
}


#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
/// write `contents` to `file`, creating it if necessary
struct WriteFileArgs {
	/// the path of the file, will be created if it doesn't already exist
	file: std::path::PathBuf,
	/// the contents to write to the file
	contents: String,
}
pub fn tool_write_file() -> genai::chat::Tool {
	let mut schema = schemars::schema_for!(WriteFileArgs).to_value();
	remove_schema_title(&mut schema);
	genai::chat::Tool::new("write_file")
		.with_schema(schema)
}
async fn run_write_file(path_env: &mut utils::PathEnv, WriteFileArgs { file, contents }: WriteFileArgs) -> JsonResult {
	path_env.file_is_allowed(&file, PermKind::Write)?;

	// TODO figure out whether it matters that this parent might in fact be the parent of cwd
	if let Some(parent) = file.parent() {
		tokio::fs::create_dir_all(parent)
			.await.map_err(|e| format!("unable to create parent directories for {}: {e}", file.display()))?;
	}

	use tokio::io::AsyncWriteExt;
	tokio::fs::OpenOptions::new().write(true).create(true).truncate(true).open(&file)
		.await.map_err(|e| format!("unable to open file {}: {e}", file.display()))?
		.write_all(contents.as_bytes())
		.await.map_err(|e| format!("unable to write to {}: {e}", file.display()))?;

	Ok(serde_json::json!(format!("write_file successful")))
}


#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct ReplaceSpanArgs {
	/// the path of the file
	file: std::path::PathBuf,
	/// the text that will be replaced, including whitespace
	prev_span: String,
	/// the text doing the replacing, including whitespace
	next_span: String,
}
pub fn tool_replace_span() -> genai::chat::Tool {
	let mut schema = schemars::schema_for!(ReplaceSpanArgs).to_value();
	remove_schema_title(&mut schema);
	genai::chat::Tool::new("replace_span")
		.with_description("in `file` replace all instances of `prev_span` with `next_span`")
		.with_schema(schema)
}
async fn run_replace_span(path_env: &mut utils::PathEnv, ReplaceSpanArgs { file, prev_span, next_span }: ReplaceSpanArgs) -> JsonResult {
	path_env.file_is_allowed(&file, PermKind::Write)?;

	if prev_span.is_empty() {
		return Err(format!("prev_span must not be empty"));
	}

	let content = tokio::fs::read_to_string(&file)
		.await.map_err(|e| format!("io error while reading {}: {e}", file.display()))?;

	if content.find(&prev_span).is_none() {
		return Err(format!("prev_span argument not found in {}", file.display()));
	}

	let new_content = content.replace(&prev_span, &next_span);
	tokio::fs::write(&file, new_content)
		.await.map_err(|e| format!("io error while reading {}: {e}", file.display()))?;

	Ok(serde_json::json!(format!("replace_span successful")))
}


#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
/// replace a section of text in a file, marked by anchors immediately before and after it
struct ReplaceSectionArgs {
	/// the path of the file
	file: std::path::PathBuf,
	/// the text that comes immediately before the text to be replaced, which must match precisely including whitespace
	/// this text will remain in the file
	/// this text must be unique in the file
	begin_anchor: String,
	/// the text that should be written in the file starting after begin_anchor
	replacement_text: String,
	/// the text that comes immediately after the text to be replaced, which must match precisely including whitespace
	/// this text will remain in the file
	/// this text doesn't have to be unique in the file, the first match after begin_anchor will be used
	end_anchor: String,
}
pub fn tool_replace_section() -> genai::chat::Tool {
	let mut schema = schemars::schema_for!(ReplaceSectionArgs).to_value();
	remove_schema_title(&mut schema);
	genai::chat::Tool::new("replace_section")
		.with_schema(schema)
}
async fn run_replace_section(
	path_env: &mut utils::PathEnv,
	ReplaceSectionArgs { file, begin_anchor, replacement_text, end_anchor }: ReplaceSectionArgs,
) -> JsonResult {
	path_env.file_is_allowed(&file, PermKind::Write)?;

	if begin_anchor.is_empty() || end_anchor.is_empty() {
		return Err(format!("begin_anchor and end_anchor must not be empty"));
	}

	let content = tokio::fs::read_to_string(&file)
		.await.map_err(|e| format!("io error while reading {}: {e}", file.display()))?;

	let new_content = do_replace_section(&content, &begin_anchor, &replacement_text, &end_anchor)
		.map_err(|e| match e {
			ReplaceSectionError::BeginNotFound => format!("begin_anchor argument not found in {}", file.display()),
			ReplaceSectionError::BeginNotUnique => format!("begin_anchor is found multiple times in {}", file.display()),
			ReplaceSectionError::EndNotFound => format!("end_anchor argument not found in {}", file.display()),
		})?;

	tokio::fs::write(&file, new_content)
		.await.map_err(|e| format!("io error while reading {}: {e}", file.display()))?;

	Ok(serde_json::json!(format!("replace_section successful")))
}

#[derive(Debug)]
enum ReplaceSectionError {
	BeginNotFound,
	BeginNotUnique,
	EndNotFound,
}

fn do_replace_section(
	content: &str,
	begin_anchor: &str, replacement_text: &str, end_anchor: &str,
) -> Result<String, ReplaceSectionError> {
	let mut new_content = String::new();
	let mut cursor = utils::StrCursor::new(&content);

	// add everything up to and including begin_anchor
	new_content.push_str(
		cursor.advance_past(&begin_anchor).ok_or(ReplaceSectionError::BeginNotFound)?
	);
	// ensure begin_anchor is unique
	if cursor.remaining().find(&begin_anchor).is_some() {
		return Err(ReplaceSectionError::BeginNotUnique);
	}
	// throw away the stuff up to end_anchor
	let _ = cursor.advance_to(&end_anchor).ok_or(ReplaceSectionError::EndNotFound)?;
	// add the actual new target text
	new_content.push_str(&replacement_text);
	// and add everything else after that
	new_content.push_str(cursor.into_remaining());

	Ok(new_content)
}

#[test]
fn test_replace_section() {
	let content = "aaa bbb stuff to replace bbb ccc";
	let begin_anchor = "aaa bbb ";
	let replacement_text = "now this";
	let end_anchor = " bbb ccc";
	assert_eq!(
		do_replace_section(content, begin_anchor, replacement_text, end_anchor).unwrap(),
		"aaa bbb now this bbb ccc",
	);

	let content = "aaa
	bbb
		stuff to replace
all these things
		aren't good trying to

					get rid of them
	bbb ccc
";
	let begin_anchor = "aaa
	bbb
";
	let replacement_text = "	aligned
stuff  that
			is much more
	reasonable
";
	let end_anchor = "	bbb ccc
";
	let expected = "aaa
	bbb
	aligned
stuff  that
			is much more
	reasonable
	bbb ccc
";
	assert_eq!(do_replace_section(content, begin_anchor, replacement_text, end_anchor).unwrap(), expected);
}




// fn basic_grep(
// 	root: &std::path::PathBuf, pattern: &str
// ) -> anyhow::Result<Vec<(std::path::PathBuf, u64, String)>> {
// 	let matcher = grep::regex::RegexMatcherBuilder::new()
// 		.case_smart(true)
// 		.build(pattern)?;

// 	// The builder defaults already respect: .gitignore, .ignore,
// 	// .git/info/exclude, your global gitignore, ignore files in parent
// 	// directories, and it skips hidden files.
// 	let mut wb = ignore::WalkBuilder::new(root);

// 	// --- extra rule sources, delete what you don't want ---

// 	// A gitignore-syntax file from anywhere on disk (lowest precedence).
// 	wb.add_ignore("/etc/mytool/builtin.ignore");

// 	// A per-directory file found during the crawl, like ripgrep's .rgignore
// 	// (higher precedence than .ignore files).
// 	wb.add_custom_ignore_filename(".mytoolignore");

// 	// Globs checked before all ignore files: "!x" force-skips, "x" whitelists
// 	// even if some gitignore would have excluded it.
// 	let mut ob = ignore::overrides::OverrideBuilder::new(root);
// 	ob.add("!target")?;
// 	ob.add("!*.lock")?;
// 	let ob = ob.build()?;
// 	// ob.matched(path, is_dir)
// 	wb.overrides(ob);

// 	// One searcher for the whole run: it owns the reusable line buffer.
// 	let mut searcher = grep::searcher::Searcher::new();
// 	let mut matches = Vec::new();

// 	for entry in wb.build() {
// 		let entry = entry?; // walk errors (permissions, loops) surface here
// 		if !entry.file_type().map_or(false, |ft| ft.is_file()) {
// 			continue;
// 		}
// 		let path = entry.path().to_path_buf();

// 		// search_path handles mmap and quits on binary (NUL) data for you.
// 		searcher.search_path(
// 			&matcher,
// 			&path,
// 			// Line number + &str for matching lines; non-UTF-8 lines skipped.
// 			grep::searcher::sinks::UTF8(|lnum, line| {
// 				matches.push((
// 					path.clone(),
// 					lnum,
// 					line.trim_end_matches(['\n', '\r']).to_string(),
// 				));
// 				Ok(true)
// 			}),
// 		)?; // per-file search errors (I/O, invalid UTF-16, ...) surface here
// 	}

// 	Ok(matches)
// }


// /// One hit: (file, 1-based line number, line text without the terminator).
// pub type Match = (std::path::PathBuf, grep::searcher::LineNumber, String);

// pub struct Finder {
// 	pub pattern: String,
// 	/// gitignore-syntax rule files loaded from any source you like.
// 	pub extra_ignore_files: Vec<std::path::PathBuf>,
// 	/// Highest-precedence globs; a leading '!' force-skips a path.
// 	pub override_globs: Vec<String>,
// 	/// Per-directory file treated like .gitignore, e.g. ".mytoolignore".
// 	pub custom_ignore_filename: Option<String>,
// 	/// 0 = one thread per logical CPU (the default).
// 	pub threads: usize,
// }

// impl Finder {
// 	pub fn search(self, roots: &[std::path::PathBuf]) -> anyhow::Result<impl Iterator<Item = Match>> {
// 		let matcher = grep::regex::RegexMatcherBuilder::new()
// 			.case_smart(true) // uppercase in pattern => case sensitive, like ripgrep
// 			.build(&self.pattern)?;

// 		let mut wb = ignore::WalkBuilder::new(&roots[0]);
// 		for root in &roots[1..] {
// 			wb.add(root);
// 		}
// 		// Rule sources, from where the walker itself already handles defaults:
// 		//   .ignore, .gitignore, .git/info/exclude, global gitignore, parents.
// 		// Hidden files/dirs and parent-dir ignore files are respected by default.
// 		for file in &self.extra_ignore_files {
// 			wb.add_ignore(file); // lowest precedence of all ignore-file sources
// 		}
// 		if let Some(name) = &self.custom_ignore_filename {
// 			wb.add_custom_ignore_filename(name); // higher precedence than .ignore files
// 		}
// 		if !self.override_globs.is_empty() {
// 			let mut ob = ignore::overrides::OverrideBuilder::new(&roots[0]);
// 			for glob in &self.override_globs {
// 				ob.add(glob)?;
// 			}
// 			wb.overrides(ob.build()?); // checked before ALL ignore files
// 		}
// 		wb.threads(self.threads);
// 		wb.max_filesize(Some(16 * 1024 * 1024)); // skip monster files cheaply

// 		let (tx, rx) = std::sync::mpsc::channel::<Match>();
// 		let walker = wb.build_parallel();

// 		// Run the walk on a helper thread so search() can return an iterator.
// 		std::thread::spawn(move || {
// 			let tx = tx; // moved ownership; dropped when this thread body ends
// 			walker.run(|| {
// 				// Called once per worker thread: one Searcher each, because it
// 				// owns the reusable line buffer and per-file scratch state.
// 				let searcher = grep::searcher::SearcherBuilder::new()
// 					.line_number(true) // default, but the tuple needs it
// 					.build(); // binary-quit on NUL + mmap are the defaults too
// 				Box::new(Visitor {
// 					matcher: matcher.clone(),
// 					searcher,
// 					tx: tx.clone(),
// 				})
// 			});
// 			// tx drops here -> channel closes -> consumer's iterator ends.
// 		});

// 		Ok(rx.into_iter())
// 	}
// }

// struct Visitor {
// 	matcher: grep::regex::RegexMatcher,
// 	searcher: grep::searcher::Searcher,
// 	tx: std::sync::mpsc::Sender<Match>,
// }

// impl ignore::ParallelVisitor for Visitor {
// 	fn visit(&mut self, entry: Result<ignore::DirEntry, ignore::Error>) -> ignore::WalkState {
// 		let entry = match entry {
// 			Ok(e) => e,
// 			Err(err) => {
// 				eprintln!("walk error: {err}");
// 				return ignore::WalkState::Skip;
// 			}
// 		};
// 		if !entry.file_type().map_or(false, |ft| ft.is_file()) {
// 			return ignore::WalkState::Skip;
// 		}

// 		let path = entry.path().to_path_buf();
// 		let tx = self.tx.clone();

// 		// search_path: opens the file and uses a memory map when possible,
// 		// and quits early on binary data (NUL byte) by default.
// 		let result = self.searcher.search_path(
// 			&self.matcher,
// 			&path,
// 			// The UTF8 sink: line number + line as &str; non-UTF-8 lines
// 			// are skipped silently.
// 			grep::searcher::sinks::UTF8(|lnum, line| {
// 				tx.send((
// 					path.clone(),
// 					lnum,
// 					line.trim_end_matches(['\n', '\r']).to_string(),
// 				))
// 				.map(|_| true)
// 				.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
// 				// Returning false stops searching this file — happens if the
// 				// consumer dropped the iterator early.
// 			}),
// 		);
// 		if let Err(err) = result {
// 			eprintln!("{}: {}", path.display(), err);
// 		}
// 	}
// }





// fn basic_grep(
// 	search_pattern: &String,
// 	search_dir: &String,
// ) -> anyhow::Result<Vec<(std::path::PathBuf, usize, String)>> {
// 	use anyhow::Context;

// 	// RegexMatcher is Send + Sync, so share one across all worker threads.
// 	// It's built on regex-automata, so literal/prefilter optimizations
// 	// (the bulk of ripgrep's regex speed) come for free.
// 	let matcher = grep::regex::RegexMatcherBuilder::new()
// 		.case_insensitive(false)
// 		.build(search_pattern.as_str())
// 		.with_context(|| format!("bad pattern: {search_pattern}"))?;

// 	// Rules from your own sources: highest precedence, beats every
// 	// ignore file found on disk.
// 	let mut overrides = ignore::overrides::OverrideBuilder::new(&search_dir);
// 	//
// 	overrides.add("logs.local.txt")?;


// 	let overrides = overrides.build()?;

// 	let mut walker = ignore::WalkBuilder::new(&search_dir);
// 	walker
// 		.hidden(false) // hidden files and directories, which I don't inherently want to be ignored, only gitignored things and the
// 		.parents(true) // TODO this is more complicated, I don't think I want to do this, or I want to choose explicitly which directories count and how the git everything is navigated
// 		.git_ignore(true) // .gitignore
// 		.git_exclude(true) // .git/info/exclude
// 		.git_global(true) // user's global gitignore
// 		.ignore(true) // .ignore files, which I guess are just a tooling convention. seems reasonable to exclude!
// 		.require_git(false) // honor .gitignore even outside a git repo, also TODO and have to think about it
// 		.overrides(overrides)
// 		// .threads(num_cpus::get())
// 		;

// 	walker.build_parallel().run(|| {
// 		// Runs once per worker thread: build thread-local state here.
// 		let mut searcher = grep::searcher::SearcherBuilder::new()
// 			.line_number(true)
// 			// Quit at the first NUL byte. This is what makes binary files
// 			// cheap instead of slow and noisy — ripgrep uses exactly this.
// 			.binary_detection(grep::searcher::BinaryDetection::quit(0))
// 			.build();

// 		Box::new(move |entry| {
// 			let entry = match entry {
// 				Ok(entry) => entry,
// 				Err(err) => {
// 					eprintln!("walk error: {err}");
// 					return ignore::WalkState::Continue;
// 				}
// 			};
// 			if !entry.file_type().is_some_and(|ft| ft.is_file()) {
// 				return ignore::WalkState::Continue;
// 			}
// 			let path = entry.path();
// 			let result = searcher.search_path(
// 				&matcher,
// 				path,
// 				grep::searcher::sinks::UTF8(|lnum, line| {
// 					print!("{}:{lnum}:{line}", path.display());
// 					Ok(true)
// 				}),
// 			);
// 			if let Err(err) = result {
// 				eprintln!("{}: {err}", path.display());
// 			}
// 			ignore::WalkState::Continue
// 		})
// 	});

// 	Ok(())
// }
