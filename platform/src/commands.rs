//! UI-level commands from peripheral inputs (tray, hotkeys, CLI pipe).
//! Distinct from core Events: these are *requests from humans*, the shell
//! decides which apply in the current state.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UiCmd {
    /// Bring the window up.
    Show,
    /// Cancel the running timer / OS grace (panic button).
    Cancel,
    /// Toggle pause/resume.
    PauseToggle,
    /// Quit the app.
    Quit,
}
