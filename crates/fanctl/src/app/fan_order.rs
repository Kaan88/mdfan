//! Keep every control keyed by its physical header, even in a reordered table.
use super::{FanApp, logic};
use fanctl_core::config::{CHANNEL_COUNT, Config};
use mdshared_ui::dropdown::Dropdown;

pub(super) fn order(config: &Config, count: usize) -> [usize; CHANNEL_COUNT] {
    let mut result = std::array::from_fn(|i| i);
    let mut seen = [false; CHANNEL_COUNT];
    let mut pos = 0;
    for i in config
        .fan_layout
        .iter()
        .flatten()
        .map(|&i| usize::from(i))
        .chain(0..count)
    {
        if i < count && i < CHANNEL_COUNT && !seen[i] {
            result[pos] = i;
            seen[i] = true;
            pos += 1;
        }
    }
    result
}

impl FanApp {
    pub(super) fn may_group(&self, i: usize) -> bool {
        let channel = logic::channel_of(&self.edit, i);
        channel.is_some()
            && self
                .headers()
                .get(i)
                .is_some_and(|h| h.configured(channel).min_duty() == 0)
    }

    pub(super) fn group_picker(&self, index: usize) -> Dropdown<usize> {
        let peers = self.edit.fan_group(index as u8).unwrap_or_default();
        let mut options = vec![(0, "Independent".into())];
        let mut selected = 0;
        for i in 0..self.headers().len() {
            if i == index || !self.may_group(i) {
                continue;
            }
            let name = &logic::channel_of(&self.edit, i).unwrap().name;
            if peers.contains(&(i as u8)) {
                if selected != 0 {
                    continue;
                }
                selected = options.len();
                options.push((i + 1, format!("With {name}")));
            } else {
                options.push((i + 1, format!("Join {name}")));
            }
        }
        Dropdown::new(options, selected)
    }

    fn complete_order(&mut self) {
        for i in 0..self.headers().len() as u8 {
            if self.edit.fan_group(i).is_none() {
                self.edit.fan_layout.push(vec![i]);
            }
        }
    }

    pub(super) fn group_with(&mut self, id: u8, choice: usize) {
        if !self.may_group(id.into()) {
            return;
        }
        if choice == 0 {
            self.edit.ungroup(id);
        } else {
            let other = choice - 1;
            if other == usize::from(id)
                || !self.may_group(other)
                || self
                    .edit
                    .fan_group(id)
                    .is_some_and(|g| g.contains(&(other as u8)))
            {
                return;
            }
            let profile = logic::channel_of(&self.edit, other)
                .unwrap()
                .profile
                .clone();
            self.complete_order();
            for group in &mut self.edit.fan_layout {
                group.retain(|&i| i != id);
            }
            self.edit.fan_layout.retain(|g| !g.is_empty());
            if let Some(group) = self
                .edit
                .fan_layout
                .iter_mut()
                .find(|g| g.contains(&(other as u8)))
            {
                group.push(id);
                self.edit
                    .channels
                    .iter_mut()
                    .find(|c| c.index == id)
                    .unwrap()
                    .profile = profile;
            }
        }
        self.sync_channels();
    }

    pub(super) fn move_fan(&mut self, id: u8, down: bool) {
        self.complete_order();
        let groups = &mut self.edit.fan_layout;
        if let Some(pos) = groups.iter().position(|g| g.contains(&id)) {
            let next = if down { pos + 1 } else { pos.saturating_sub(1) };
            if next < groups.len() {
                groups.swap(pos, next);
            }
        }
    }

    pub(super) fn assign_fan_profile(&mut self, id: u8, choice: usize) {
        let profile = choice
            .checked_sub(1)
            .and_then(|i| self.edit.profiles.get(i))
            .map(|p| p.name.clone());
        let group = self.edit.fan_group(id).unwrap_or(&[id]).to_vec();
        for c in &mut self.edit.channels {
            if group.contains(&c.index) {
                c.profile.clone_from(&profile);
            }
        }
        self.sync_channels();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Layout, Page, T};
    use crate::demo::DemoStatus;
    use fanctl_core::board::BoardIdentity;
    use mdshared_text::Bitmap;
    use mdshared_ui::gfx::{Gfx, Painter};

    #[test]
    fn order_and_groups_preserve_physical_targets_and_independent_floors() {
        let id =
            BoardIdentity::from_strings("Gigabyte Technology Co., Ltd.", "B650 GAMING X AX V2");
        let board = id.description.unwrap();
        let mut cfg = Config::generic_for(board);
        cfg.channels[4].min_duty = 38;
        let mut app = FanApp::new(
            cfg.clone(),
            false,
            None,
            Box::new(DemoStatus::new(Config::example())),
            None,
        );
        app.board = id;
        app.edit = cfg;
        app.go_to_page(Page::Fans);
        app.organizing = true;
        app.sync_channels();
        let choice = app.dds[10]
            .options()
            .iter()
            .position(|(value, _)| *value == 1)
            .unwrap();
        app.choose(T::ChanProfile(4), choice);
        assert_eq!(&order(&app.edit, 5)[..5], &[0, 4, 1, 2, 3]);
        app.move_fan(0, true);
        assert_eq!(&order(&app.edit, 5)[..5], &[1, 0, 4, 2, 3]);
        let mut bmp = Bitmap::new(860, 600);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let l = Layout::compute(&mut p, &app, 860.0, 600.0);
        let up = l.up[0];
        assert_eq!(
            app.plain_target(&l, up.cx(), up.cy()),
            Some(T::MoveFan(0, false))
        );
        app.draw_all(&mut p, (860.0, 600.0), false, true, |_, _| {});
        app.organizing = false;
        app.sync_channels();
        app.choose(T::ChanProfile(4), 3);
        for i in [0, 4] {
            assert_eq!(app.edit.channels[i].profile.as_deref(), Some("Case"));
        }
        assert_eq!(app.edit.channels[4].min_duty, 38);
        assert_eq!(app.edit.channels[0].min_duty, 30);
        assert_eq!(
            Config::from_toml_for_board(&app.edit.to_toml(), Some(board)).unwrap(),
            app.edit
        );
        app.group_with(4, 0);
        app.assign_fan_profile(4, 1);
        assert_eq!(app.edit.channels[0].profile.as_deref(), Some("Case"));
        app.edit.fan_layout = vec![vec![3, 1]];
        assert!(app.edit.validate_for_board(Some(board)).is_err());
        app.edit.fan_layout = vec![vec![2, 2]];
        assert!(app.edit.validate_for_board(Some(board)).is_err());
    }
}
