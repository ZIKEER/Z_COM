slint::include_modules!();

#[derive(Clone, Default)]
pub(crate) struct Wake(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Wake {
    fn begin_tick(&self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }

    pub fn notify(&self) {
        use std::sync::atomic::Ordering;
        if !self.0.swap(true, Ordering::AcqRel) {
            if slint::invoke_from_event_loop(app::schedule).is_err() {
                self.begin_tick();
            }
        }
    }
}

fn model<Item: Clone + 'static>(items: impl IntoIterator<Item = Item>) -> slint::ModelRc<Item> {
    std::rc::Rc::new(slint::VecModel::from(items.into_iter().collect::<Vec<_>>())).into()
}

pub(crate) mod app;
mod event_spool;
pub(crate) mod events;
pub(crate) mod plot;
pub(crate) mod receive;
mod receive_buffer;
pub(crate) mod tasks;
pub(crate) mod terminal;
