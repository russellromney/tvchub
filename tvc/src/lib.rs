//! TVC Core Library - Tony's Version Control
//!
//! A simple content-addressable version control system using SHA-256 and zstd compression.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub use sha256::{digest, try_digest};

/// Maximum file size in bytes (5 MB)
pub const MAX_FILE_SIZE: u64 = 5 * 1024 * 1024;

/// Error type for TVC operations
#[derive(Debug)]
pub enum TvcError {
    Io(std::io::Error),
    ObjectNotFound(String),
    ParseError(String),
    InvalidObjectType { expected: String, found: String },
    FileTooLarge { path: String, size: u64, max: u64 },
}

impl std::fmt::Display for TvcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TvcError::Io(e) => write!(f, "IO error: {}", e),
            TvcError::ObjectNotFound(hash) => write!(f, "Object not found: {}", hash),
            TvcError::ParseError(msg) => write!(f, "Parse error: {}", msg),
            TvcError::InvalidObjectType { expected, found } => {
                write!(f, "Invalid object type: expected {}, found {}", expected, found)
            }
            TvcError::FileTooLarge { path, size, max } => {
                write!(f, "File too large: {} is {} bytes (max {} bytes)", path, size, max)
            }
        }
    }
}

impl std::error::Error for TvcError {}

impl From<std::io::Error> for TvcError {
    fn from(e: std::io::Error) -> Self {
        TvcError::Io(e)
    }
}

/// A commit object containing tree reference, parent, author, and message
#[derive(Debug, Clone)]
pub struct Commit {
    pub tree: String,
    pub parent: String,
    pub author: String,
    pub message: String,
}

impl Commit {
    /// Parse a commit from its raw string representation
    pub fn parse(content: &str) -> Result<Self, TvcError> {
        let (typ, rest) = content
            .split_once("\0")
            .ok_or_else(|| TvcError::ParseError("missing header delimiter".into()))?;

        if !typ.starts_with("commit") {
            return Err(TvcError::InvalidObjectType {
                expected: "commit".into(),
                found: typ.into(),
            });
        }

        let (tree_line, rest) = rest
            .split_once("\n")
            .ok_or_else(|| TvcError::ParseError("missing tree field".into()))?;
        let (_, tree) = tree_line
            .split_once("\t")
            .ok_or_else(|| TvcError::ParseError("malformed tree field".into()))?;

        let (parent_line, rest) = rest
            .split_once("\n")
            .ok_or_else(|| TvcError::ParseError("missing parent field".into()))?;
        let (_, parent) = parent_line
            .split_once("\t")
            .ok_or_else(|| TvcError::ParseError("malformed parent field".into()))?;

        let (author_line, rest) = rest
            .split_once("\n")
            .ok_or_else(|| TvcError::ParseError("missing author field".into()))?;
        let (_, author) = author_line
            .split_once("\t")
            .ok_or_else(|| TvcError::ParseError("malformed author field".into()))?;

        let (_, message) = rest
            .split_once("\t")
            .ok_or_else(|| TvcError::ParseError("missing message field".into()))?;

        Ok(Commit {
            tree: tree.to_string(),
            parent: parent.to_string(),
            author: author.to_string(),
            message: message.to_string(),
        })
    }

    /// Serialize commit to its stored format
    pub fn to_object_string(&self) -> String {
        format!(
            "commit \0tree\t{}\nparent\t{}\nauthor\t{}\nmessage\t{}",
            self.tree, self.parent, self.author, self.message
        )
    }
}

/// A tree object representing a directory's contents
#[derive(Debug, Clone, Default)]
pub struct Tree {
    /// Subdirectories: (name, Tree)
    pub trees: Vec<(String, Tree)>,
    /// Files: (name, blob_hash)
    pub blobs: Vec<(String, String)>,
}

impl Tree {
    /// Load a tree from an object hash
    pub fn from_hash(repo_path: &Path, hash: &str) -> Result<Self, TvcError> {
        let content = decompress_object(repo_path, hash)?;
        Tree::parse(&content)
    }

    /// Parse a tree from its raw string representation
    pub fn parse(content: &str) -> Result<Self, TvcError> {
        let (typ, rest) = content
            .split_once("\0")
            .ok_or_else(|| TvcError::ParseError("missing header delimiter".into()))?;

        if !typ.starts_with("tree") {
            return Err(TvcError::InvalidObjectType {
                expected: "tree".into(),
                found: typ.into(),
            });
        }

        let mut blobs = Vec::new();
        let mut tree_refs = Vec::new();

        for line in rest.lines() {
            if line.starts_with("blob\t") {
                if let Some((name_part, hash)) = line.split_once(" ") {
                    if let Some((_, name)) = name_part.split_once("\t") {
                        blobs.push((name.to_string(), hash.to_string()));
                    }
                }
            } else if line.starts_with("tree\t") {
                if let Some((name_part, hash)) = line.split_once(" ") {
                    if let Some((_, name)) = name_part.split_once("\t") {
                        tree_refs.push((name.to_string(), hash.to_string()));
                    }
                }
            }
        }

        Ok(Tree { trees: Vec::new(), blobs })
            .map(|mut t| {
                // Note: trees are loaded lazily or need repo_path context
                // For now, store just the references
                t.trees = tree_refs.iter().map(|(n, _)| (n.clone(), Tree::default())).collect();
                t
            })
    }

    /// Parse a tree and recursively load subtrees
    pub fn from_hash_recursive(repo_path: &Path, hash: &str) -> Result<Self, TvcError> {
        let content = decompress_object(repo_path, hash)?;
        Tree::parse_recursive(repo_path, &content)
    }

    /// Parse tree content and recursively load subtrees
    fn parse_recursive(repo_path: &Path, content: &str) -> Result<Self, TvcError> {
        let (typ, rest) = content
            .split_once("\0")
            .ok_or_else(|| TvcError::ParseError("missing header delimiter".into()))?;

        if !typ.starts_with("tree") {
            return Err(TvcError::InvalidObjectType {
                expected: "tree".into(),
                found: typ.into(),
            });
        }

        let mut blobs = Vec::new();
        let mut trees = Vec::new();

        for line in rest.lines() {
            if line.starts_with("blob\t") {
                if let Some((name_part, hash)) = line.split_once(" ") {
                    if let Some((_, name)) = name_part.split_once("\t") {
                        blobs.push((name.to_string(), hash.to_string()));
                    }
                }
            } else if line.starts_with("tree\t") {
                if let Some((name_part, hash)) = line.split_once(" ") {
                    if let Some((_, name)) = name_part.split_once("\t") {
                        let subtree = Tree::from_hash_recursive(repo_path, hash)?;
                        trees.push((name.to_string(), subtree));
                    }
                }
            }
        }

        Ok(Tree { trees, blobs })
    }

    /// Recreate the filesystem from this tree
    pub fn generate_fs(&self, repo_path: &Path, dest: &Path) -> Result<(), TvcError> {
        fs::create_dir_all(dest)?;

        for (filename, blob_hash) in &self.blobs {
            let content = decompress_object_bytes(repo_path, blob_hash)?;
            fs::write(dest.join(filename), content)?;
        }

        for (dirname, subtree) in &self.trees {
            subtree.generate_fs(repo_path, &dest.join(dirname))?;
        }

        Ok(())
    }
}

/// Decompress an object from the repository
pub fn decompress_object(repo_path: &Path, hash: &str) -> Result<String, TvcError> {
    let path = repo_path.join("objects").join(hash);
    let file = File::open(&path).map_err(|_| TvcError::ObjectNotFound(hash.to_string()))?;

    let mut buf = String::new();
    let mut decoder = zstd::Decoder::new(file)?;
    decoder.read_to_string(&mut buf)?;
    decoder.finish();

    Ok(buf)
}

/// Decompress an object and return raw bytes
pub fn decompress_object_bytes(repo_path: &Path, hash: &str) -> Result<Vec<u8>, TvcError> {
    let path = repo_path.join("objects").join(hash);
    let file = File::open(&path).map_err(|_| TvcError::ObjectNotFound(hash.to_string()))?;

    let mut buf = Vec::new();
    let mut decoder = zstd::Decoder::new(file)?;
    decoder.read_to_end(&mut buf)?;
    decoder.finish();

    Ok(buf)
}

/// Compress and store content as an object, returning the hash
pub fn compress_object(repo_path: &Path, content: &[u8]) -> Result<String, TvcError> {
    let hash = digest(content);
    let dest = repo_path.join("objects").join(&hash);

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let file = File::create(&dest)?;
    let mut encoder = zstd::Encoder::new(file, 3)?;
    encoder.write_all(content)?;
    encoder.finish()?;

    Ok(hash)
}

/// Compress a file and store it as an object
/// Returns an error if the file exceeds MAX_FILE_SIZE
pub fn compress_file(repo_path: &Path, source: &Path) -> Result<String, TvcError> {
    // Check file size
    let metadata = fs::metadata(source)?;
    if metadata.len() > MAX_FILE_SIZE {
        return Err(TvcError::FileTooLarge {
            path: source.display().to_string(),
            size: metadata.len(),
            max: MAX_FILE_SIZE,
        });
    }

    let hash = try_digest(source).map_err(|e| TvcError::Io(std::io::Error::new(
        std::io::ErrorKind::Other,
        e.to_string(),
    )))?;

    let dest = repo_path.join("objects").join(&hash);

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }

    let input = File::open(source)?;
    let output = File::create(&dest)?;
    let mut encoder = zstd::Encoder::new(output, 3)?;
    std::io::copy(&mut &input, &mut encoder)?;
    encoder.finish()?;

    Ok(hash)
}

/// Get the current HEAD reference
pub fn get_head(repo_path: &Path) -> Result<Option<String>, TvcError> {
    let head_path = repo_path.join("HEAD");
    match fs::read_to_string(&head_path) {
        Ok(s) if s.is_empty() => Ok(None),
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(TvcError::Io(e)),
    }
}

/// Set the HEAD reference
pub fn set_head(repo_path: &Path, hash: &str) -> Result<(), TvcError> {
    fs::write(repo_path.join("HEAD"), hash)?;
    Ok(())
}

/// Initialize a new TVC repository
pub fn init_repo(path: &Path) -> Result<(), TvcError> {
    // Create the repo directory if it doesn't exist
    fs::create_dir_all(path)?;
    let tvc_path = path.join(".tvc");
    fs::create_dir(&tvc_path)?;
    fs::write(tvc_path.join("HEAD"), "")?;
    fs::create_dir(tvc_path.join("objects"))?;
    Ok(())
}

/// Check if a path is a TVC repository
pub fn is_repo(path: &Path) -> bool {
    path.join(".tvc").exists()
}

/// Read ignore rules from .tvcignore
/// Always includes .tvc and .git directories
pub fn read_ignore_rules(path: &Path) -> Vec<PathBuf> {
    let ignore_path = path.join(".tvcignore");
    let mut rules: Vec<PathBuf> = fs::read_to_string(&ignore_path)
        .unwrap_or_default()
        .lines()
        .map(PathBuf::from)
        .collect();

    // Always ignore .tvc and .git
    rules.push(PathBuf::from("./.tvc"));
    rules.push(PathBuf::from("./.git"));

    rules
}

/// Recursively read a directory, calling a callback for each file
pub fn read_dir_recursive<F>(dir: &Path, ignore: &[PathBuf], cb: &F) -> Result<(), TvcError>
where
    F: Fn(&Path),
{
    if !dir.is_dir() {
        return Err(TvcError::Io(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            format!("{} is not a directory", dir.display()),
        )));
    }

    for entry in fs::read_dir(dir)? {
        let path = entry?.path();

        if ignore.iter().any(|i| i == &path) {
            continue;
        }

        if path.is_dir() {
            read_dir_recursive(&path, ignore, cb)?;
        } else {
            cb(&path);
        }
    }

    Ok(())
}

/// Generate a tree object from a directory, storing all files
pub fn generate_tree(repo_path: &Path, dir: &Path, ignore: &[PathBuf]) -> Result<String, TvcError> {
    if !dir.is_dir() {
        return Err(TvcError::Io(std::io::Error::new(
            std::io::ErrorKind::NotADirectory,
            format!("{} is not a directory", dir.display()),
        )));
    }

    let mut output = "tree \0".to_string();

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();

        if ignore.iter().any(|i| i == &path) {
            continue;
        }

        let name = path.file_name().unwrap().to_str().unwrap();

        if path.is_dir() {
            let tree_content = generate_tree(repo_path, &path, ignore)?;
            let hash = compress_object(repo_path, tree_content.as_bytes())?;
            output += &format!("tree\t{} {}\n", name, hash);
        } else if path.is_file() {
            let hash = compress_file(repo_path, &path)?;
            output += &format!("blob\t{} {}\n", name, hash);
        }
    }

    // Store the tree object itself
    let _tree_hash = compress_object(repo_path, output.as_bytes())?;

    // Return the content (not the hash) so caller can use it
    Ok(output)
}

/// Create a commit object
pub fn create_commit(
    repo_path: &Path,
    tree_hash: &str,
    parent_hash: &str,
    author: &str,
    message: &str,
) -> Result<String, TvcError> {
    let commit = Commit {
        tree: tree_hash.to_string(),
        parent: parent_hash.to_string(),
        author: author.to_string(),
        message: message.to_string(),
    };

    let content = commit.to_object_string();
    compress_object(repo_path, content.as_bytes())
}

/// List all object hashes in the repository
pub fn list_objects(repo_path: &Path) -> Result<Vec<String>, TvcError> {
    let objects_path = repo_path.join("objects");
    let mut hashes = Vec::new();

    if objects_path.exists() {
        for entry in fs::read_dir(&objects_path)? {
            let entry = entry?;
            if let Some(name) = entry.file_name().to_str() {
                hashes.push(name.to_string());
            }
        }
    }

    Ok(hashes)
}

/// Check if an object exists
pub fn object_exists(repo_path: &Path, hash: &str) -> bool {
    repo_path.join("objects").join(hash).exists()
}

/// Collect all object hashes referenced by a commit (recursively)
pub fn collect_objects_from_commit(repo_path: &Path, commit_hash: &str) -> Result<Vec<String>, TvcError> {
    let mut objects = vec![commit_hash.to_string()];

    let commit_content = decompress_object(repo_path, commit_hash)?;
    let commit = Commit::parse(&commit_content)?;

    // Add tree hash and collect tree objects
    collect_objects_from_tree(repo_path, &commit.tree, &mut objects)?;

    Ok(objects)
}

/// Recursively collect all object hashes from a tree
fn collect_objects_from_tree(repo_path: &Path, tree_hash: &str, objects: &mut Vec<String>) -> Result<(), TvcError> {
    objects.push(tree_hash.to_string());

    let content = decompress_object(repo_path, tree_hash)?;
    let (_, rest) = content.split_once("\0").ok_or_else(|| TvcError::ParseError("missing header".into()))?;

    for line in rest.lines() {
        if let Some((_, hash)) = line.split_once(" ") {
            if line.starts_with("blob\t") {
                objects.push(hash.to_string());
            } else if line.starts_with("tree\t") {
                collect_objects_from_tree(repo_path, hash, objects)?;
            }
        }
    }

    Ok(())
}
