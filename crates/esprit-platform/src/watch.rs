use anyhow::Result;
use notify::{recommended_watcher, Event, EventKind, RecursiveMode, Watcher};
use std::{
    path::Path,
    sync::mpsc::{sync_channel, RecvTimeoutError},
    time::Duration,
};

/// A dirty bit is sufficient: every refresh reconciles the entire tree, including
/// deletes, missed rename pairs and new ignore rules. Never queue individual paths.
pub fn watch(root: impl AsRef<Path>) -> Result<()> {
    let root = root.as_ref().canonicalize()?;
    let (tx, rx) = sync_channel(1);
    let mut watcher = recommended_watcher(move |event: notify::Result<Event>| {
        if !matches!(
            event,
            Ok(Event {
                kind: EventKind::Access(_),
                ..
            })
        ) {
            let _ = tx.try_send(());
        }
    })?;
    watcher.watch(&root, RecursiveMode::Recursive)?;
    loop {
        esprit_index::index(&root)?;
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(()) => std::thread::sleep(Duration::from_millis(150)),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("watcher disconnected"),
        }
    }
}
