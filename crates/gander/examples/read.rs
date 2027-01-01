// SPDX-License-Identifier: 0BSD

use gander::{Changes, FileKind, FileState, Filter, Gander, Query, WatchedRoot};
use std::error::Error;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let root = Gander::new().watch("src").await?;
    let query = Query { filter: Filter::Kind(FileKind::File), ..Query::default() };
    if let Changes::Fresh { files } = root.query(query).await?.changes {
        for file in files {
            match read(&root, &file).await? {
                Some(contents) => println!("{}: {} bytes", file.path, contents.len()),
                None => println!("{} has changed since the query", file.path),
            }
        }
    }
    Ok(())
}

async fn read(
    root: &WatchedRoot,
    file: &FileState,
) -> Result<Option<Vec<u8>>, Box<dyn Error>> {
    let path = root.path().join(file.path.to_path_buf());
    let contents = file.state.read_file(&path, Vec::new(), |contents, part| {
        contents.extend_from_slice(part);
        Ok(())
    })?;
    if contents.is_none() {
        root.look_again(vec![file.path.clone()]).await?;
    }
    Ok(contents)
}
