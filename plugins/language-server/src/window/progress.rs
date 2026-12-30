//! Work reported by one server process.

use lsp_types::{ProgressParams, ProgressParamsValue, ProgressToken, WorkDoneProgress};

use crate::connection::short_text;

/// Active work in start order. New work replaces the oldest entry at the limit.
#[derive(Default)]
pub(crate) struct Progress(Vec<Work>);

struct Work {
    token: ProgressToken,
    title: String,
    message: Option<String>,
    percentage: Option<u32>,
}

impl Progress {
    pub(crate) fn update(&mut self, params: ProgressParams) -> String {
        let ProgressParamsValue::WorkDone(value) = params.value;
        let index = self.0.iter().position(|work| work.token == params.token);
        match value {
            WorkDoneProgress::Begin(begin) => {
                if let Some(index) = index {
                    self.0.remove(index);
                } else if self.0.len() == 64 {
                    self.0.remove(0);
                }
                let title = short_text(&begin.title);
                self.0.push(Work {
                    token: params.token,
                    title: title.clone(),
                    message: begin.message.as_deref().map(short_text),
                    percentage: begin.percentage.filter(|percent| *percent <= 100),
                });
                format!("Progress began: {title}")
            }
            WorkDoneProgress::Report(report) => {
                let Some(index) = index else {
                    return "Progress report without a begin".into();
                };
                let work = &mut self.0[index];
                if let Some(message) = report.message {
                    work.message = Some(short_text(&message));
                }
                if let Some(percent) = report.percentage.filter(|percent| *percent <= 100) {
                    work.percentage = Some(percent);
                }
                format!("Progress reported: {}", work.label())
            }
            WorkDoneProgress::End(_) => match index {
                Some(index) => format!("Progress ended: {}", self.0.remove(index).title),
                None => "Progress end without a begin".into(),
            },
        }
    }

    /// The most recently started work stays visible until it ends: its
    /// title with any percentage, the share done from 0.0 to 1.0 if known,
    /// and its latest message.
    pub(crate) fn current(&self) -> Option<(String, Option<f32>, Option<&str>)> {
        let work = self.0.last()?;
        let mut title = work.title.clone();
        if let Some(percent) = work.percentage {
            title.push_str(&format!(" {percent}%"));
        }
        let message = work
            .message
            .as_deref()
            .filter(|message| !message.is_empty());
        let done = work.percentage.map(|percent| percent as f32 / 100.);
        Some((title, done, message))
    }

    pub(crate) fn is_active(&self) -> bool {
        !self.0.is_empty()
    }
}

impl Work {
    fn label(&self) -> String {
        let mut label = self.title.clone();
        if let Some(percent) = self.percentage {
            label.push_str(&format!(" {percent}%"));
        }
        if let Some(message) = self
            .message
            .as_deref()
            .filter(|message| !message.is_empty())
        {
            label.push_str(&format!(" · {message}"));
        }
        label
    }
}
