//! How the replay answers `TriggerGameAction`. It never forwards anything to a game: it decides
//! a status, as the game would, and logs the call.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use sc_telemetry_proto::v1::{ListTriggerableActionsResponse, TriggerGameActionStatus};
use serde::{Deserialize, Serialize};

/// The game refuses the same action again within this long.
pub const RATE_LIMIT: Duration = Duration::from_millis(200);
/// The game cuts a hold to this long.
pub const MAX_HOLD: Duration = Duration::from_secs(10);

/// A `TriggerGameActionStatus` the replay can answer with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActionStatus {
    Ok,
    UnknownAction,
    MapInactive,
    RateLimited,
    Failed,
    HoldNotAllowed,
    Filtered,
}

impl ActionStatus {
    pub const ALL: [Self; 7] = [
        Self::Ok,
        Self::UnknownAction,
        Self::MapInactive,
        Self::RateLimited,
        Self::Failed,
        Self::HoldNotAllowed,
        Self::Filtered,
    ];

    pub fn proto(self) -> TriggerGameActionStatus {
        match self {
            Self::Ok => TriggerGameActionStatus::Ok,
            Self::UnknownAction => TriggerGameActionStatus::UnknownAction,
            Self::MapInactive => TriggerGameActionStatus::MapInactive,
            Self::RateLimited => TriggerGameActionStatus::RateLimited,
            Self::Failed => TriggerGameActionStatus::Failed,
            Self::HoldNotAllowed => TriggerGameActionStatus::HoldNotAllowed,
            Self::Filtered => TriggerGameActionStatus::Filtered,
        }
    }

    /// The name used on the command line: `ok`, `unknown-action`, `rate-limited`...
    pub fn name(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::UnknownAction => "unknown-action",
            Self::MapInactive => "map-inactive",
            Self::RateLimited => "rate-limited",
            Self::Failed => "failed",
            Self::HoldNotAllowed => "hold-not-allowed",
            Self::Filtered => "filtered",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.name() == text)
    }
}

/// How the replay decides a status.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ActionMode {
    /// `OK` for every call.
    Accept,
    /// The game's rules, as far as they're documented: only listed actions, holds only for
    /// holdable ones, 200 ms between triggers of an action, nothing while a hold of it runs,
    /// and `FILTERED` while the frame being played has a menu open or isn't in game.
    #[default]
    GameLike,
    /// The same status for every call.
    Always(ActionStatus),
}

/// What the frame being played says about the game, for `FILTERED`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GameView {
    pub menu_open: bool,
    /// `false` while loading or in the front end.
    pub in_game: bool,
}

/// The game-like rules' memory: which actions exist, when each last fired, and running holds.
pub(crate) struct ActionRules {
    holdable: HashMap<String, bool>,
    last: HashMap<String, Instant>,
    held_until: HashMap<String, Instant>,
}

impl ActionRules {
    pub fn new(list: &ListTriggerableActionsResponse) -> Self {
        Self {
            holdable: list
                .actions
                .iter()
                .map(|a| (a.action_name.clone(), a.holdable))
                .collect(),
            last: HashMap::new(),
            held_until: HashMap::new(),
        }
    }

    /// The status and message for one call. `view` is `None` before the first frame.
    pub fn decide(
        &mut self,
        mode: ActionMode,
        action: &str,
        hold_ms: Option<u32>,
        view: Option<GameView>,
        now: Instant,
    ) -> (ActionStatus, String) {
        match mode {
            ActionMode::Accept => (ActionStatus::Ok, LOGGED.to_owned()),
            ActionMode::Always(status) => (status, format!("Replay: always {}.", status.name())),
            ActionMode::GameLike => self.game_like(action, hold_ms, view, now),
        }
    }

    fn game_like(
        &mut self,
        action: &str,
        hold_ms: Option<u32>,
        view: Option<GameView>,
        now: Instant,
    ) -> (ActionStatus, String) {
        let refuse = |status, message: &str| (status, message.to_owned());
        let Some(&holdable) = self.holdable.get(action) else {
            return refuse(
                ActionStatus::UnknownAction,
                "Not in the recorded ListTriggerableActions.",
            );
        };
        let hold = hold_ms.filter(|&ms| ms > 0);
        if hold.is_some() && !holdable {
            return refuse(ActionStatus::HoldNotAllowed, "This action isn't holdable.");
        }
        if self.held_until.get(action).is_some_and(|&t| t > now) {
            return refuse(ActionStatus::RateLimited, "A hold of this action is still running.");
        }
        if self.last.get(action).is_some_and(|&t| now < t + RATE_LIMIT) {
            return refuse(ActionStatus::RateLimited, "Triggered again within 200 ms.");
        }
        if let Some(view) = view {
            if view.menu_open {
                return refuse(ActionStatus::Filtered, "A menu is open in the frame being played.");
            }
            if !view.in_game {
                return refuse(ActionStatus::Filtered, "The frame being played isn't in game.");
            }
        }
        self.last.insert(action.to_owned(), now);
        if let Some(ms) = hold {
            let hold = Duration::from_millis(ms.into()).min(MAX_HOLD);
            self.held_until.insert(action.to_owned(), now + hold);
        }
        (ActionStatus::Ok, LOGGED.to_owned())
    }
}

const LOGGED: &str = "Replay: logged, not sent to a game.";

#[cfg(test)]
mod tests {
    use super::*;
    use sc_telemetry_proto::v1::TriggerableAction;

    fn rules() -> ActionRules {
        ActionRules::new(&ListTriggerableActionsResponse {
            actions: vec![
                TriggerableAction {
                    action_name: "tap".into(),
                    category: String::new(),
                    holdable: false,
                },
                TriggerableAction {
                    action_name: "hold".into(),
                    category: String::new(),
                    holdable: true,
                },
            ],
        })
    }

    const IN_GAME: Option<GameView> = Some(GameView {
        menu_open: false,
        in_game: true,
    });

    #[test]
    fn game_like_rules() {
        let mut r = rules();
        let t0 = Instant::now();
        let mut decide = |action: &str, hold, view, at_ms: u64| {
            r.decide(ActionMode::GameLike, action, hold, view, t0 + Duration::from_millis(at_ms))
                .0
        };
        assert_eq!(decide("nope", None, IN_GAME, 0), ActionStatus::UnknownAction);
        assert_eq!(decide("tap", Some(100), IN_GAME, 0), ActionStatus::HoldNotAllowed);
        assert_eq!(decide("tap", Some(0), IN_GAME, 0), ActionStatus::Ok, "0 is a tap");
        assert_eq!(decide("tap", None, IN_GAME, 150), ActionStatus::RateLimited);
        assert_eq!(decide("tap", None, IN_GAME, 200), ActionStatus::Ok);
        let menu = Some(GameView {
            menu_open: true,
            in_game: true,
        });
        assert_eq!(decide("tap", None, menu, 1000), ActionStatus::Filtered);
        assert_eq!(decide("tap", None, None, 1000), ActionStatus::Ok, "no frame yet: no filter");

        // A hold blocks the action until it ends, at most 10 s.
        assert_eq!(decide("hold", Some(60_000), IN_GAME, 0), ActionStatus::Ok);
        assert_eq!(decide("hold", None, IN_GAME, 9_999), ActionStatus::RateLimited);
        assert_eq!(decide("hold", None, IN_GAME, 10_000), ActionStatus::Ok);
    }

    #[test]
    fn other_modes() {
        let mut r = rules();
        let now = Instant::now();
        assert_eq!(r.decide(ActionMode::Accept, "nope", Some(5), None, now).0, ActionStatus::Ok);
        let always = ActionMode::Always(ActionStatus::Failed);
        assert_eq!(r.decide(always, "tap", None, IN_GAME, now).0, ActionStatus::Failed);
        assert_eq!(ActionStatus::parse("hold-not-allowed"), Some(ActionStatus::HoldNotAllowed));
    }
}
