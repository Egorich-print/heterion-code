//! Test-only driver: advance only after the actual view rendered the expected state.
use super::*;

pub(super) fn enabled() -> bool {
    std::env::var("HC_WINDOW_SMOKE").as_deref() == Ok("1")
        && std::env::var("HC_PROVIDER").as_deref() == Ok("heterion-router")
        && std::env::var("HC_MODEL").as_deref() == Ok("fixture/window")
        && std::env::var_os("HETERION_ROUTER_PORT").is_some()
}

impl HarnessView {
    pub(super) fn drive_fixture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(step) = self.smoke_step else { return };
        let last = self.rows.back();
        let expected = match step {
            0 => self.phase == Phase::Ready,
            1 => self.coffee_on && !self.coffee_pending,
            2 => !self.coffee_on && !self.coffee_pending,
            3 => self.phase == Phase::Running && last.is_some_and(|row| row.text == "Начало · "),
            4 => self.phase == Phase::Finished(FinishReason::Cancelled),
            5 => self.phase == Phase::Ask && self.pending.is_some(),
            6 | 8 => {
                self.phase == Phase::Finished(FinishReason::Done)
                    && last.is_some_and(|r| r.text == "Ответ: 42")
            }
            7 => self.phase == Phase::Finished(FinishReason::Failed),
            9 => {
                self.phase == Phase::Finished(FinishReason::Done) && last.is_some_and(|r| r.clipped)
            }
            10 => self.phase == Phase::Running && last.is_some_and(|row| row.text == "Начало · "),
            _ => false,
        };
        if !expected {
            return;
        }
        self.smoke_step = None;
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |view, cx| {
                eprintln!("fixture frame={step} rows={}", view.rows.len());
                view.smoke_step = Some(step + 1);
                match step {
                    0 | 1 => view.toggle_coffee(cx),
                    3 => view.cancel(cx),
                    5 => view.decide(view.pending.as_ref().unwrap().id, false, cx),
                    10 => view.close(window.window_handle(), cx),
                    _ => {
                        let text = match step {
                            2 | 9 => "slow",
                            4 => "ask",
                            6 => "cut",
                            7 => "ok",
                            8 => "long",
                            _ => unreachable!(),
                        };
                        view.prompt.update(cx, |p, _| p.text = text.into());
                        view.submit(cx);
                    }
                }
            });
        });
    }
}
