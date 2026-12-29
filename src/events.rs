//! Turns a channel receiver into an Iced subscription.

use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use iced::Subscription;
use iced::futures::{Stream, stream};
use tokio::sync::mpsc::UnboundedReceiver;

/// A receiver the subscription takes once; the name identifies the subscription.
pub struct Rx<T>(
    pub Arc<Mutex<Option<UnboundedReceiver<T>>>>,
    pub &'static str,
);

impl<T> Hash for Rx<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.1.hash(state);
    }
}

fn stream_of<T: Send + 'static>(rx: &Rx<T>) -> impl Stream<Item = Arc<T>> + use<T> {
    let taken = rx.0.lock().ok().and_then(|mut g| g.take());
    stream::unfold(taken, |r| async move {
        let mut r = r?;
        let e = r.recv().await?;
        Some((Arc::new(e), Some(r)))
    })
}

pub fn subscription<T: Send + Sync + 'static>(rx: Rx<T>) -> Subscription<Arc<T>> {
    Subscription::run_with(rx, stream_of::<T>)
}
