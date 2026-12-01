//! 后台任务：一条通道，送回来的是“在界面线程上做什么”。

use crate::app::App;
use nailong_core::cancel::{self, Token};
use nailong_core::progress::{Progress, Sink, from_fn};
use std::sync::{Arc, Mutex, mpsc};

pub type Done = Box<dyn FnOnce(&mut App) + Send>;

/// 带进度、能取消的大任务，同一时间只有一个。
pub struct Task {
    pub title: String,
    pub progress: Arc<Mutex<Progress>>,
    pub token: Token,
}

impl App {
    /// 小活：读文件、查列表。做完在界面线程上 `done`。
    pub fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = work();
            let _ = tx.send(Box::new(move |app: &mut App| done(app, result)) as Done);
            ctx.request_repaint();
        });
    }

    /// 大活：占着任务栏，有进度，能取消。已经有一个在做就不开始。
    pub fn start<T: Send + 'static>(
        &mut self,
        title: &str,
        work: impl FnOnce(&Sink) -> nailong_core::error::Result<T> + Send + 'static,
        done: impl FnOnce(&mut App, nailong_core::error::Result<T>) + Send + 'static,
    ) -> bool {
        if let Some(task) = &self.task {
            self.error = Some(format!("正在{}，等它做完", task.title));
            return false;
        }
        let progress = Arc::new(Mutex::new(Progress::stage(title)));
        let token = cancel::reset();
        let sink: Sink = {
            let progress = progress.clone();
            let ctx = self.ctx.clone();
            from_fn(move |p| {
                if let Ok(mut slot) = progress.lock() {
                    *slot = p;
                }
                ctx.request_repaint();
            })
        };
        self.task = Some(Task {
            title: title.to_string(),
            progress,
            token: token.clone(),
        });
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        cancel::spawn(token, move || {
            let result = work(&sink);
            let _ = tx.send(Box::new(move |app: &mut App| {
                app.task = None;
                done(app, result);
            }) as Done);
            ctx.request_repaint();
        });
        true
    }

    pub fn poll_tasks(&mut self) {
        while let Ok(done) = self.rx.try_recv() {
            done(self);
        }
    }
}

pub fn channel() -> (mpsc::Sender<Done>, mpsc::Receiver<Done>) {
    mpsc::channel()
}

/// 任务的结果变成提示。取消不算错。
pub fn report(app: &mut App, result: nailong_core::error::Result<String>) {
    match result {
        Ok(text) => app.notice(text),
        Err(nailong_core::Error::Cancelled) => app.notice("已取消"),
        Err(e) => app.error = Some(e.to_string()),
    }
}
