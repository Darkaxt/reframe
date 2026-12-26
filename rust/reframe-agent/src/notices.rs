//! Recovery-console notices must never hold up a process supervisor or owner teardown.
use std::{
    io::Write,
    sync::{mpsc, Arc, Mutex},
};

pub type JobNotice = Arc<dyn Fn(String, bool) + Send + Sync>;

pub fn console_notices(mut output: impl Write + Send + 'static) -> std::io::Result<JobNotice> {
    let (tx, rx) = mpsc::sync_channel::<String>(16);
    let dropped = Arc::new(Mutex::new(false));
    let overflow = dropped.clone();
    // A selected Windows terminal can block forever, so never join this writer.
    std::thread::Builder::new()
        .name("agent-notices".into())
        .spawn(move || {
            for notice in rx {
                let _ = writeln!(output, "\n{notice}. Use /jobs ID for output.");
                let omitted = std::mem::take(&mut *overflow.lock().unwrap());
                if omitted {
                    let _ = writeln!(output, "[background notices omitted; inspect /jobs]");
                }
            }
        })?;
    Ok(Arc::new(move |text, _| {
        // Record overflow before the writer can check the last queued item.
        // Neither side holds this lock across I/O.
        let mut omitted = dropped.lock().unwrap();
        if tx.try_send(text).is_err() {
            *omitted = true;
        }
    }))
}
