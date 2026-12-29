//! How far back a list goes. Counted in hours, so that no time zone or midnight matters.

use gitxium_i18n::t;
use gpui_kit::{
    App, IntoElement, Window,
    component::{
        Sizable as _,
        button::{Button, ButtonVariants as _},
        menu::{DropdownMenu as _, PopupMenuItem},
    },
};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::icons::IconName;

const DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    #[default]
    Any,
    Day,
    Week,
    Month,
}

impl Period {
    pub const ALL: [Self; 4] = [Self::Any, Self::Day, Self::Week, Self::Month];

    pub fn title(self) -> String {
        match self {
            Self::Any => t!("app.period.any"),
            Self::Day => t!("app.period.day"),
            Self::Week => t!("app.period.week"),
            Self::Month => t!("app.period.month"),
        }
    }

    /// The first second that still belongs to it.
    pub fn start(self) -> i64 {
        self.start_from(Timestamp::now().as_second())
    }

    fn start_from(self, now: i64) -> i64 {
        let days = match self {
            Self::Any => return i64::MIN,
            Self::Day => 1,
            Self::Week => 7,
            Self::Month => 30,
        };
        now.saturating_sub(days * DAY)
    }
}

/// A button with the chosen period that opens the choice.
pub fn picker(
    id: &'static str,
    chosen: Period,
    pick: impl Fn(Period, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    Button::new(id)
        .small()
        .ghost()
        .icon(IconName::Clock)
        .label(chosen.title())
        .accessibility_label(t!("app.period.label", period = chosen.title()))
        .dropdown_menu(move |menu, _, _| {
            Period::ALL.iter().fold(menu, |menu, period| {
                let (period, pick) = (*period, pick.clone());
                menu.item(
                    PopupMenuItem::new(period.title())
                        .checked(period == chosen)
                        .on_click(move |_, window, cx| pick(period, window, cx)),
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_reach_back_from_now() {
        let now = 1_800_000_000;
        assert_eq!(Period::Day.start_from(now), now - DAY);
        assert_eq!(Period::Month.start_from(now), now - 30 * DAY);
        assert!(Period::Any.start_from(now) < 0);
    }
}
