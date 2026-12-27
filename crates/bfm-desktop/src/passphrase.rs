//! The passphrase form shown inside the backup dialogs.
//!
//! It is its own view, so the validation message and the confirm button's
//! state follow the fields as they change; the dialog builder itself is not
//! re-run on every keystroke.

use std::rc::Rc;

use bfm_core::SecretString;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputContentType, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::*;

use crate::model;

/// Backup asks twice; restore asks once.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Confirmation {
    Repeat,
    Once,
}

pub type Submit = Rc<dyn Fn(SecretString, &mut Window, &mut App)>;

pub struct PassphraseForm {
    first: Entity<InputState>,
    repeat: Option<Entity<InputState>>,
    lines: Vec<SharedString>,
    confirm_label: SharedString,
    on_submit: Submit,
    _subscriptions: Vec<Subscription>,
}

impl PassphraseForm {
    pub fn new(
        confirmation: Confirmation,
        lines: Vec<SharedString>,
        confirm_label: impl Into<SharedString>,
        on_submit: Submit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let masked = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .masked(true)
                    .placeholder(placeholder)
            })
        };
        let first = masked("Passphrase", window, cx);
        let repeat =
            (confirmation == Confirmation::Repeat).then(|| masked("Repeat passphrase", window, cx));
        // Changing either field re-validates the pair.
        let mut subscriptions = vec![cx.subscribe(&first, |_, _, _: &InputEvent, cx| cx.notify())];
        if let Some(repeat) = &repeat {
            subscriptions.push(cx.subscribe(repeat, |_, _, _: &InputEvent, cx| cx.notify()));
        }
        Self {
            first,
            repeat,
            lines,
            confirm_label: confirm_label.into(),
            on_submit,
            _subscriptions: subscriptions,
        }
    }

    pub fn first_input(&self) -> &Entity<InputState> {
        &self.first
    }

    fn problem(&self, cx: &App) -> Option<&'static str> {
        let first = self.first.read(cx).value();
        match &self.repeat {
            Some(repeat) => model::passphrase_problem(&first, &repeat.read(cx).value()),
            None => model::passphrase_problem(&first, &first),
        }
    }

    /// Blanks both fields. Called however the dialog closes. The submitted
    /// `SecretString` is zeroed when dropped, but the text inputs keep their
    /// own copies, which cannot be zeroed; blanking them is the best available.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for input in std::iter::once(&self.first).chain(self.repeat.iter()) {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.problem(cx).is_some() {
            return;
        }
        let secret = SecretString::from(self.first.read(cx).value().to_string());
        self.clear(window, cx);
        window.close_dialog(cx);
        (self.on_submit)(secret, window, cx);
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.clear(window, cx);
        window.close_dialog(cx);
    }
}

impl Render for PassphraseForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.problem(cx);
        let theme = cx.theme();
        v_flex()
            .gap_3()
            .child(
                Input::new(&self.first)
                    .content_type(InputContentType::Password)
                    .mask_toggle(),
            )
            .children(self.repeat.as_ref().map(|repeat| {
                Input::new(repeat)
                    .content_type(InputContentType::Password)
                    .mask_toggle()
            }))
            .child(
                div()
                    .h(px(18.))
                    .text_sm()
                    .text_color(theme.danger)
                    .children(problem),
            )
            .child(
                v_flex()
                    .gap_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .children(self.lines.iter().cloned().map(|line| div().child(line))),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("passphrase-cancel")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    )
                    .child(
                        Button::new("passphrase-confirm")
                            .primary()
                            .label(self.confirm_label.clone())
                            .disabled(problem.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}
