use std::fs;
use std::io;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) struct ClaimedRequest {
    pub(super) raw: String,
    pub(super) read_at: SystemTime,
}

pub(super) fn take_request(slot: &Path, claimed: &Path) -> io::Result<Option<ClaimedRequest>> {
    // Windows can rename the same file through two handles opened on the
    // source concurrently. Serialize the claim before either watcher opens it.
    #[cfg(windows)]
    let _claim_lock = {
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(slot.with_file_name(".request-claim-lock"))?;
        match lock.try_lock() {
            Ok(()) => lock,
            Err(fs::TryLockError::WouldBlock) => return Ok(None),
            Err(fs::TryLockError::Error(error)) => return Err(error),
        }
    };

    match fs::rename(slot, claimed) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }

    let request = fs::read_to_string(claimed);
    let read_at = SystemTime::now();
    if let Err(err) = fs::remove_file(claimed) {
        eprintln!("[chat-probe] cannot remove {}: {err}", claimed.display());
    }
    let raw = request?;
    // Empty files are revoked. The public slot may already contain a different request.
    if raw.is_empty() {
        return Ok(None);
    }
    // Archive the bytes that were read. Revocation can still truncate the original inode.
    let archive = slot.with_file_name("request.consumed");
    if let Err(err) = crate::atomic_file::atomic_write(&archive, &raw, "probe archive") {
        eprintln!("[chat-probe] cannot archive request: {err}");
    }
    Ok(Some(ClaimedRequest { raw, read_at }))
}

pub(super) fn claim_expired(claim_before_ms: Option<u64>, read_at: SystemTime) -> bool {
    claim_before_ms.is_some_and(|deadline| {
        let elapsed = read_at.duration_since(UNIX_EPOCH).unwrap_or_default();
        elapsed.as_millis() >= u128::from(deadline)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn concurrent_watchers_claim_one_legacy_request_and_ignore_an_abandoned_claim() {
        let inbox = tempfile::tempdir().unwrap();
        let slot = inbox.path().join("request.json");
        let abandoned = inbox.path().join(".request-claimed-stopped");
        let archive = inbox.path().join("request.consumed");
        let request = r#"{"prompt":"legacy request"}"#;
        fs::write(&abandoned, r#"{"prompt":"already claimed"}"#).unwrap();
        fs::write(&slot, request).unwrap();
        fs::write(&archive, "earlier request").unwrap();
        let barrier = Barrier::new(2);

        let requests = std::thread::scope(|scope| {
            let watchers = ["first", "second"].map(|name| {
                let claimed = inbox.path().join(format!(".request-claimed-{name}"));
                let (slot, barrier) = (&slot, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    take_request(slot, &claimed).unwrap()
                })
            });
            watchers.map(|watcher| watcher.join().unwrap())
        });
        assert_eq!(
            requests
                .iter()
                .flatten()
                .map(|claimed| claimed.raw.as_str())
                .collect::<Vec<_>>(),
            [request]
        );
        assert!(!slot.exists());
        assert!(abandoned.exists());
        assert_eq!(fs::read_to_string(archive).unwrap(), request);
    }

    #[test]
    fn reopened_watcher_discards_a_revoked_request() {
        let inbox = tempfile::tempdir().unwrap();
        let slot = inbox.path().join("request.json");
        let claimed = inbox.path().join(".request-claimed-reopened");
        fs::write(&slot, "").unwrap();
        assert!(take_request(&slot, &claimed).unwrap().is_none());
        assert!(!slot.exists());
        assert!(!claimed.exists());
    }

    #[test]
    fn archive_failure_leaves_the_request_claimed_and_available_once() {
        let inbox = tempfile::tempdir().unwrap();
        let slot = inbox.path().join("request.json");
        let claimed = inbox.path().join(".request-claimed-reopened");
        let request = r#"{"prompt":"still delivered"}"#;
        fs::write(&slot, request).unwrap();
        fs::create_dir(inbox.path().join("request.consumed")).unwrap();
        assert_eq!(take_request(&slot, &claimed).unwrap().unwrap().raw, request);
        assert!(!claimed.exists());
        assert!(take_request(&slot, &claimed).unwrap().is_none());
    }

    #[test]
    fn completed_read_at_the_deadline_is_expired_even_after_a_successful_claim() {
        use std::time::Duration;

        let inbox = tempfile::tempdir().unwrap();
        let slot = inbox.path().join("request.json");
        let claimed = inbox.path().join(".request-claimed-reopened");
        fs::write(&slot, r#"{"prompt":"late","claimBeforeMs":0}"#).unwrap();
        let request = take_request(&slot, &claimed).unwrap().unwrap();
        assert!(claim_expired(Some(0), request.read_at));
        assert!(!slot.exists());

        let ms = |milliseconds| UNIX_EPOCH + Duration::from_millis(milliseconds);
        assert!(!claim_expired(Some(17), ms(16)));
        assert!(claim_expired(Some(17), ms(17)));
        assert!(claim_expired(Some(17), ms(18)));
        assert!(!claim_expired(None, ms(18)));
    }
}
