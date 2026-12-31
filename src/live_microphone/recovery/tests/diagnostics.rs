use super::*;
use std::panic::AssertUnwindSafe;
use std::panic::catch_unwind;
use std::panic::resume_unwind;
use std::sync::Mutex;

fn interrupt_lock<T>(mutex: &Mutex<T>) {
    // Poison only this fixture without running application panic hooks.
    let _interruption = catch_unwind(AssertUnwindSafe(|| {
        let _held = mutex.lock().unwrap();
        resume_unwind(Box::new(()));
    }));
    assert!(mutex.is_poisoned());
}

#[test]
fn recover_worker_poison_separately_from_an_active_transcript_writer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut plan = plan(root.path());
    plan.target = None;
    let journal = plan
        .open(Utc::now(), Some(&root.path().join("one.txt")))?
        .unwrap();
    let open_other = || plan.open(Utc::now(), Some(&root.path().join("two.txt")));
    let held = journal.lock().unwrap();
    let busy = open_other().err().expect("busy writer");
    assert!(busy.to_string().contains("busy"));
    assert!(!plan.queue.snapshot().attention());
    drop(held);
    let row = accept(&plan)?;
    row.bind(Some(&journal), None)?;
    plan.queue.fault.hold(&["source-create", "explicit"]);
    row.complete(synthetic_result("recoverable"));
    plan.close(Some(&journal));
    interrupt_lock(&journal);
    interrupt_lock(&row.receipt);
    let issue = open_other().err().expect("poisoned writer");
    assert!(issue.to_string().contains("panicked"));
    let report = plan.queue.snapshot();
    assert!(report.issue.unwrap().contains("panicked"));
    assert!(report.pending[0].can_flush);
    assert!(
        report.pending[0]
            .issue
            .as_ref()
            .unwrap()
            .contains("panicked")
    );
    assert!(row.diagnostic().unwrap().contains("panicked"));
    assert!(plan.queue.journal_issue().unwrap().contains("panicked"));
    plan.queue.fault.hold(&[]);
    assert!(!plan.queue.flush(None)?.unsaved());
    assert!(!journal.is_poisoned() && !row.receipt.is_poisoned());
    assert_eq!(
        fs::read_to_string(root.path().join("one.txt"))?
            .matches("recoverable")
            .count(),
        1
    );
    Ok(())
}

#[test]
fn saved_retry_reports_bad_event_line_or_manifest_without_echoing_payload() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    row.complete(synthetic_result("fixture"));
    let events = plan.store.events_path(row.id);
    let manifest = plan.store.manifest_path(row.id);
    let queue = RecoveryQueue::default();
    let problem = || {
        let error = queue
            .retained(plan.store.clone(), row.id, true, false)
            .unwrap_err();
        let message = format!("{error:#}");
        assert!(!message.contains("do-not-echo"));
        message
    };
    let initial = fs::read_to_string(&events)?;
    let start = initial.lines().next().unwrap();
    fs::write(&events, format!("{start}\n{{\"do-not-echo\":\n"))?;
    let damaged = problem();
    assert!(
        damaged.contains("line 2") && damaged.contains("byte"),
        "{damaged}"
    );
    fs::write(&events, b"\xff\n")?;
    let utf8 = problem();
    assert!(
        utf8.contains("line 1") && utf8.contains("index 0"),
        "{utf8}"
    );
    fs::remove_file(events)?;
    fs::write(&manifest, b"{\"do-not-echo\": @}")?;
    let damaged = problem();
    assert!(
        damaged.contains("manifest") && damaged.contains("byte"),
        "{damaged}"
    );
    fs::write(&manifest, b"\xff")?;
    assert!(problem().contains("index 0"));
    assert!(!queue.unsaved());
    Ok(())
}

#[test]
fn recognition_status_preserves_deep_causes_only_on_the_local_owner() -> Result<()> {
    let root = tempfile::tempdir()?;
    let plan = plan(root.path());
    let row = accept(&plan)?;
    let mut result = Results::default();
    let cause = || eyre::eyre!("synthetic-sensitive-detail {} root-cause", "🧪".repeat(640));
    result.set_words(Err(cause()), 8000);
    result.set_phones(Err(cause()));
    row.complete(result);
    let local = row.diagnostic().unwrap();
    assert_eq!(local.matches("root-cause").count(), 2);
    assert_eq!(local.matches("[omitted]").count(), 2);
    let status = facet_json::to_string(&plan.queue.snapshot())?;
    assert!(!status.contains("synthetic-sensitive-detail") && !status.contains("root-cause"));
    Ok(())
}
