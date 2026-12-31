//! Reads the feeds, on a thread with its own database connection.
use crate::{app::app, ipc::Reply, net, notes, win};
use readapp::logic::{db, feeds};
use serde_json::Value;
use std::cell::{Cell, RefCell};

#[derive(Default)]
pub struct Scan {
    timer: Cell<usize>,
    /// Who waits for the scan that runs now. None: no scan.
    running: RefCell<Option<Vec<Reply>>>,
}

fn notify(result: &Value) {
    let count = |key: &str, one: &str| {
        let n = result[key].as_u64().unwrap_or(0);
        (n > 0).then(|| format!("{n} {one}{}", if n == 1 { "" } else { "s" }))
    };
    let Some(mut text) = count("newItems", "new article") else { return };
    if let Some(failed) = count("feedsFailed", "feed") {
        text += &format!(" • {failed} failed");
    }
    notes::show("Feed scan complete", &text, crate::ipc::open_feeds);
}

impl Scan {
    /// Sets the timer of the automatic scan. Called again when the user changes the interval.
    pub fn plan(&self) {
        win::cancel(self.timer.get());
        let minutes = app().setting("feedScanIntervalMinutes").as_f64().unwrap_or(60.0).clamp(5.0, 30_000.0);
        self.timer.set(win::after((minutes * 60_000.0) as u32, || {
            let app = app();
            app.scan.start(Box::new(|_| {}));
        }));
    }

    /// Scans every feed. Two scans at the same time are one: both callers get its result.
    pub fn start(&self, reply: Reply) {
        if let Some(waiting) = self.running.borrow_mut().as_mut() {
            return waiting.push(reply);
        }
        *self.running.borrow_mut() = Some(vec![reply]);
        let file = app().db_file.clone();
        win::background(
            move || feeds::scan(&db::open(&file)?, &mut |url| net::feed(url)),
            |result| {
                let app = app();
                let waiting = app.scan.running.take().unwrap_or_default();
                app.refresh_tray();
                match &result {
                    Ok(r) => {
                        notify(r);
                        app.send("feeds:scanFinished", r.clone());
                    }
                    Err(e) => crate::errlog::write("FEED SCAN", e),
                }
                waiting.into_iter().for_each(|f| f(result.clone()));
                app.scan.plan();
            },
        );
    }
}
