use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use tvc::{
    Commit, Tree, TvcError,
    compress_file, decompress_object,
    generate_tree, get_head, init_repo, is_repo,
    read_dir_recursive, read_ignore_rules, set_head,
    collect_objects_from_commit,
    digest, try_digest,
};

fn main() -> Result<(), TvcError> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let ignore_rules = read_ignore_rules(Path::new("."));
    let tvc_path = PathBuf::from("./.tvc");
    let head = get_head(&tvc_path)?.unwrap_or_default();

    if args.is_empty() {
        print_usage();
        return Ok(());
    }

    let subcommand = &args[0];

    match subcommand.as_str() {
        "init" => {
            let root = args.get(1).map(|a| a.as_str()).unwrap_or(".");
            let path = PathBuf::from(root);

            if is_repo(&path) {
                println!("error! dir is already a tvc project");
                return Ok(());
            }

            init_repo(&path)?;
            println!("created new tvc repository in \"{}/.tvc\"", path.display());
        }

        "ls" => {
            let cb = |path: &Path| {
                let hash = try_digest(path).unwrap_or("<invalid hash>".to_string());
                println!("{}\t{}", path.display(), &hash);
            };

            read_dir_recursive(Path::new("./"), &ignore_rules, &cb)?;
        }

        "compress" => {
            if args.len() == 1 {
                println!("compress: expected at least one argument");
            } else {
                for arg in args.iter().skip(1) {
                    let path = Path::new(arg);
                    let hash = compress_file(&tvc_path, path)?;
                    println!("compressed {}\t{}", path.display(), &hash);
                }
            }
        }

        "compress-all" => {
            let cb = |path: &Path| {
                match compress_file(&tvc_path, path) {
                    Ok(hash) => println!("compressed {}\t{}", path.display(), &hash),
                    Err(e) => eprintln!("error compressing {}: {}", path.display(), e),
                }
            };

            read_dir_recursive(Path::new("./"), &ignore_rules, &cb)?;
        }

        "commit" => {
            let message = args.iter().skip(1).map(|s| s.as_str()).collect::<Vec<_>>().join(" ");
            let author = "god"; // TODO: track commit author
            let parent_hash = head;

            let tree_content = generate_tree(&tvc_path, Path::new("./"), &ignore_rules)?;
            let tree_hash = digest(&tree_content);

            // Commit format
            let commit_object = format!(
                "commit \0tree\t{}\nparent\t{}\nauthor\t{}\nmessage\t{}",
                tree_hash, parent_hash, author, message
            );
            let commit_hash = digest(&commit_object);

            // Store commit object
            let dest = tvc_path.join("objects").join(&commit_hash);
            let dest_file = File::create(&dest)?;
            let mut encoder = zstd::Encoder::new(dest_file, 3)?;
            encoder.write_all(commit_object.as_bytes())?;
            encoder.finish()?;

            // Update HEAD
            set_head(&tvc_path, &commit_hash)?;
            println!("HEAD is now at: {}", commit_hash);
        }

        "checkout" => {
            if args.len() < 3 {
                println!("usage: tvc checkout <commit-hash> <destination>");
                return Ok(());
            }

            let commit_hash = &args[1];
            let dest = PathBuf::from(&args[2]);

            let commit_content = decompress_object(&tvc_path, commit_hash)?;
            let commit = Commit::parse(&commit_content)?;

            println!("commit tree {}", commit.tree);
            println!("commit message {}", commit.message);

            let tree = Tree::from_hash_recursive(&tvc_path, &commit.tree)?;
            tree.generate_fs(&tvc_path, &dest)?;

            println!("checked out to {}", dest.display());
        }

        "decompress" => {
            if args.len() < 2 {
                println!("usage: tvc decompress <hash>");
                return Ok(());
            }

            let content = decompress_object(&tvc_path, &args[1])?;
            print!("{}", content);
        }

        "log" => {
            if head.is_empty() {
                println!("no commits yet");
                return Ok(());
            }

            let mut current = head;
            while !current.is_empty() {
                let content = decompress_object(&tvc_path, &current)?;
                let commit = Commit::parse(&content)?;

                println!("commit {}", current);
                println!("Author: {}", commit.author);
                println!();
                println!("    {}", commit.message);
                println!();

                current = commit.parent;
            }
        }

        "push" => {
            if args.len() < 2 {
                println!("usage: tvc push <url>");
                println!("example: tvc push http://localhost:3000/repos/my-project");
                return Ok(());
            }

            let url = &args[1];

            if head.is_empty() {
                println!("error: no commits to push");
                return Ok(());
            }

            println!("Pushing to {}...", url);

            // Collect all objects from HEAD commit
            let objects = collect_objects_from_commit(&tvc_path, &head)?;
            println!("Found {} objects to push", objects.len());

            let agent = ureq::Agent::new_with_defaults();

            // Upload each object
            for hash in &objects {
                // Check if remote already has this object
                let check_url = format!("{}/objects/{}", url, hash);
                let exists = agent.head(&check_url).call().is_ok();

                if exists {
                    println!("  {} (exists)", &hash[..8]);
                    continue;
                }

                // Read and upload object
                let object_path = tvc_path.join("objects").join(hash);
                let content = fs::read(&object_path)?;

                let put_url = format!("{}/objects/{}", url, hash);
                match agent.put(&put_url)
                    .header("Content-Type", "application/octet-stream")
                    .send(&content[..])
                {
                    Ok(_) => println!("  {} (uploaded)", &hash[..8]),
                    Err(e) => {
                        eprintln!("error uploading {}: {}", hash, e);
                        return Ok(());
                    }
                }
            }

            // Update remote HEAD
            let head_url = format!("{}/HEAD", url);
            match agent.put(&head_url)
                .header("Content-Type", "text/plain")
                .send(head.as_bytes())
            {
                Ok(_) => println!("Updated HEAD to {}", &head[..8]),
                Err(e) => {
                    eprintln!("error updating HEAD: {}", e);
                    return Ok(());
                }
            }

            println!("Push complete!");
        }

        "clone" => {
            if args.len() < 3 {
                println!("usage: tvc clone <url> <destination>");
                println!("example: tvc clone http://localhost:3000/repos/my-project ./my-project");
                return Ok(());
            }

            let url = &args[1];
            let dest = PathBuf::from(&args[2]);

            println!("Cloning from {} to {}...", url, dest.display());

            // Create destination .tvc structure
            let dest_tvc = dest.join(".tvc");
            fs::create_dir_all(dest_tvc.join("objects"))?;
            fs::write(dest_tvc.join("HEAD"), "")?;

            let agent = ureq::Agent::new_with_defaults();

            // Fetch remote HEAD
            let head_url = format!("{}/HEAD", url);
            let remote_head = match agent.get(&head_url).call() {
                Ok(resp) => resp.into_body().read_to_string()
                    .map_err(|e| TvcError::Io(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())))?,
                Err(e) => {
                    eprintln!("error fetching HEAD: {}", e);
                    return Ok(());
                }
            };

            if remote_head.is_empty() {
                println!("Remote repository is empty");
                return Ok(());
            }

            println!("HEAD is at {}", &remote_head[..8]);

            // Recursively fetch all objects starting from HEAD
            let mut fetched = std::collections::HashSet::new();
            fetch_object_recursive(&agent, url, &remote_head, &dest_tvc, &mut fetched)?;

            println!("Fetched {} objects", fetched.len());

            // Write HEAD
            fs::write(dest_tvc.join("HEAD"), &remote_head)?;

            // Checkout to working directory
            let commit_content = decompress_object(&dest_tvc, &remote_head)?;
            let commit = Commit::parse(&commit_content)?;
            let tree = Tree::from_hash_recursive(&dest_tvc, &commit.tree)?;
            tree.generate_fs(&dest_tvc, &dest)?;

            println!("Clone complete!");
        }

        "help" | "--help" | "-h" => {
            print_usage();
        }

        any => {
            eprintln!("unknown command: {}", any);
            print_usage();
        }
    }

    Ok(())
}

/// Recursively fetch an object and all objects it references
fn fetch_object_recursive(
    agent: &ureq::Agent,
    base_url: &str,
    hash: &str,
    tvc_path: &Path,
    fetched: &mut std::collections::HashSet<String>,
) -> Result<(), TvcError> {
    if fetched.contains(hash) {
        return Ok(());
    }

    let object_path = tvc_path.join("objects").join(hash);
    if object_path.exists() {
        fetched.insert(hash.to_string());
        return Ok(());
    }

    // Fetch the object
    let object_url = format!("{}/objects/{}", base_url, hash);
    let content = match agent.get(&object_url).call() {
        Ok(resp) => {
            resp.into_body().read_to_vec()
                .map_err(|e| TvcError::Io(std::io::Error::new(std::io::ErrorKind::Other, e.to_string())))?
        }
        Err(e) => {
            return Err(TvcError::Io(std::io::Error::new(
                std::io::ErrorKind::Other,
                format!("failed to fetch object {}: {}", hash, e),
            )));
        }
    };

    // Save the object
    fs::write(&object_path, &content)?;
    fetched.insert(hash.to_string());
    println!("  {} (fetched)", &hash[..8]);

    // Decompress and check if it references other objects
    // Use bytes version to handle binary blobs
    let decompressed_bytes = tvc::decompress_object_bytes(tvc_path, hash)?;

    // Try to parse as UTF-8 to check object type
    if let Ok(decompressed) = String::from_utf8(decompressed_bytes) {
        if decompressed.starts_with("commit ") {
            // Parse commit and fetch tree
            let commit = Commit::parse(&decompressed)?;
            fetch_object_recursive(agent, base_url, &commit.tree, tvc_path, fetched)?;
        } else if decompressed.starts_with("tree ") {
            // Parse tree and fetch all referenced objects
            let (_, rest) = decompressed.split_once("\0").unwrap_or(("", ""));
            for line in rest.lines() {
                if let Some((_, hash)) = line.split_once(" ") {
                    fetch_object_recursive(agent, base_url, hash, tvc_path, fetched)?;
                }
            }
        }
    }
    // Blobs (or binary objects) don't reference other objects

    Ok(())
}

fn print_usage() {
    println!("tvc - Tony's Version Control");
    println!();
    println!("Usage: tvc <command> [args]");
    println!();
    println!("Commands:");
    println!("  init [path]           Initialize a new tvc repository");
    println!("  ls                    List tracked files with their hashes");
    println!("  commit <message>      Create a new commit");
    println!("  checkout <hash> <dst> Checkout a commit to a destination");
    println!("  log                   Show commit history");
    println!("  push <url>            Push to a remote tvchub server");
    println!("  clone <url> <dst>     Clone from a remote tvchub server");
    println!("  compress <file>       Compress a file to objects");
    println!("  compress-all          Compress all tracked files");
    println!("  decompress <hash>     Print decompressed object");
    println!("  help                  Show this help message");
}
