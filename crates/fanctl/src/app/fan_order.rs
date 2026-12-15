//! Keep every control keyed by its physical header, even in a reordered table.
use super::{Cx, Event, FanApp, KeyName, Layout, Message, MouseButton, logic};
use fanctl_core::config::{CHANNEL_COUNT, Config, FanGroup};
use mdshared_ui::dropdown::Dropdown;

pub(super) fn order(config: &Config, count: usize) -> [usize; CHANNEL_COUNT] {
    let mut result = std::array::from_fn(|i| i);
    let mut seen = [false; CHANNEL_COUNT];
    let mut pos = 0;
    for i in config
        .fan_layout
        .iter()
        .flat_map(|g| &g.members)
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
    pub(super) fn drop_target(&self, l: &Layout, x: f32, y: f32) -> Option<(u8, bool, f32)> {
        let id = self.fan_drag?;
        if !l.f_card.contains(x, y) {
            return None;
        }
        let source = self.edit.fan_group(id);
        let pos = l
            .f_visible
            .clone()
            .find(|&pos| y < l.c_reading[l.order[pos]].bottom())
            .or_else(|| l.f_visible.clone().last())?;
        let target = l.order[pos] as u8;
        if id == target || source.is_some_and(|g| g.members.contains(&target)) {
            return None;
        }
        let member = |&pos: &usize| {
            self.edit
                .fan_group(target)
                .map_or(l.order[pos] == target as usize, |g| {
                    g.members.contains(&(l.order[pos] as u8))
                })
        };
        let first = l.f_visible.clone().find(member)?;
        let last = l.f_visible.clone().rfind(member)?;
        let top = l.c_reading[l.order[first]].y;
        let bottom = l.c_reading[l.order[last]].bottom();
        let after = y >= (top + bottom) / 2.0;
        Some((target, after, if after { bottom } else { top }))
    }

    pub(super) fn drag_event(
        &mut self,
        cx: &mut Cx<'_, Message>,
        layout: Option<&Layout>,
        e: &Event,
    ) -> bool {
        match *e {
            Event::PointerMove { x, y } => self.pointer = Some((x, y)),
            Event::Release {
                x,
                y,
                button: MouseButton::Left,
            } => {
                if let Some(id) = self.fan_drag
                    && let Some((target, after, _)) = layout.and_then(|l| self.drop_target(l, x, y))
                {
                    self.move_to(id, target, after);
                }
                self.fan_drag = None;
                cx.forget_click();
            }
            Event::Key(ref k) => {
                if k.name == Some(KeyName::Escape) {
                    self.fan_drag = None;
                }
            }
            Event::Press { .. } => self.fan_drag = None,
            _ => return false,
        }
        cx.request_redraw_all();
        true
    }

    pub(super) fn may_group(&self, i: usize) -> bool {
        let channel = logic::channel_of(&self.edit, i);
        channel.is_some()
            && self
                .headers()
                .get(i)
                .is_some_and(|h| h.configured(channel).min_duty() == 0)
    }

    pub(super) fn group_picker(&self, index: usize) -> Dropdown<usize> {
        let mut options = vec![(0, "Independent".into())];
        let mut selected = 0;
        for (pos, group) in self.edit.fan_layout.iter().enumerate() {
            if let Some(name) = &group.name {
                if group.members.contains(&(index as u8)) {
                    selected = options.len();
                }
                options.push((pos + 1, name.clone()));
            }
        }
        options.push((usize::MAX, "New group".into()));
        Dropdown::new(options, selected)
    }

    fn complete_order(&mut self) {
        for i in 0..self.headers().len() as u8 {
            if !self.edit.fan_layout.iter().any(|g| g.members.contains(&i)) {
                self.edit.fan_layout.push(FanGroup::single(i));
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
            // Resolve before removing a member, which can shift or remove rows.
            let target = if choice == usize::MAX {
                None
            } else {
                let Some(group) = self.edit.fan_layout.get(choice - 1) else {
                    return;
                };
                if group.name.is_none() || group.members.contains(&id) {
                    return;
                }
                group.name.clone()
            };
            self.complete_order();
            self.edit.ungroup(id);
            let groups = &mut self.edit.fan_layout;
            let pos = groups.iter().position(|g| g.members.contains(&id)).unwrap();
            let profile = self
                .edit
                .channels
                .iter_mut()
                .find(|c| c.index == id)
                .unwrap()
                .profile
                .take();
            if let Some(name) = target {
                groups.remove(pos);
                groups
                    .iter_mut()
                    .find(|g| g.name.as_ref() == Some(&name))
                    .unwrap()
                    .members
                    .push(id);
            } else {
                let name = (1..)
                    .map(|i| format!("Group {i}"))
                    .find(|n| {
                        groups
                            .iter()
                            .all(|g| g.name.as_ref().is_none_or(|v| !v.eq_ignore_ascii_case(n)))
                    })
                    .unwrap();
                groups[pos].name = Some(name);
                groups[pos].profile = profile;
            }
        }
        self.sync_channels();
    }

    fn move_to(&mut self, id: u8, target: u8, after: bool) {
        if id == target
            || self
                .edit
                .fan_group(id)
                .is_some_and(|g| g.members.contains(&target))
        {
            return;
        }
        let previous_len = self.edit.fan_layout.len();
        self.complete_order();
        let groups = &mut self.edit.fan_layout;
        let from = groups.iter().position(|g| g.members.contains(&id)).unwrap();
        let to = groups
            .iter()
            .position(|g| g.members.contains(&target))
            .unwrap()
            + usize::from(after);
        let dest = if to > from { to - 1 } else { to };
        if dest == from {
            groups.truncate(previous_len);
            return;
        }
        let row = groups.remove(from);
        groups.insert(dest, row);
        self.sync_channels();
        self.after_edit();
    }

    pub(super) fn move_fan(&mut self, id: u8, down: bool) {
        let count = self.headers().len();
        let order = order(&self.edit, count);
        let block = self
            .edit
            .fan_group(id)
            .map(|g| g.members.as_slice())
            .unwrap_or(std::slice::from_ref(&id));
        let Some(first) = order[..count]
            .iter()
            .position(|&i| block.contains(&(i as u8)))
        else {
            return;
        };
        let next = if down {
            first + block.len()
        } else {
            first.saturating_sub(1)
        };
        if next < count {
            self.move_to(id, order[next] as u8, down);
        }
    }

    pub(super) fn assign_fan_profile(&mut self, id: u8, choice: usize) {
        let profile = choice
            .checked_sub(1)
            .and_then(|i| self.edit.profiles.get(i))
            .map(|p| p.name.clone());
        if let Some(g) = self
            .edit
            .fan_layout
            .iter_mut()
            .find(|g| g.name.is_some() && g.members.contains(&id))
        {
            g.profile = profile;
        } else if let Some(c) = self.edit.channels.iter_mut().find(|c| c.index == id) {
            c.profile = profile;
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

        app.choose(T::FanGroup(0), 1);
        app.choose(T::FanGroup(4), 1);
        app.choose(T::FanGroup(2), 1);
        assert_eq!(&order(&app.edit, 5)[..5], &[0, 4, 2, 1, 3]);
        app.move_to(4, 1, true);
        assert_eq!(&order(&app.edit, 5)[..5], &[1, 0, 4, 2, 3]);
        let mut bmp = Bitmap::new(860, 600);
        let mut gfx = Gfx::new();
        let mut p = Painter::new(&mut bmp, &mut gfx, 1.0);
        let l = Layout::compute(&mut p, &app, 860.0, 600.0);
        let handle = l.handle[0];
        assert_eq!(
            app.plain_target(&l, handle.cx(), handle.cy()),
            Some(T::MoveFan(0))
        );
        assert!(l.c_profile[0].w > 0.0 && l.c_profile[4].w == 0.0);
        app.fan_drag = Some(4);
        assert!(app.drop_target(&l, handle.cx(), handle.cy()).is_none());
        assert!(app.drop_target(&l, -1.0, -1.0).is_none());
        let other = l.c_reading[1];
        app.pointer = Some((other.cx(), other.y + 2.0));
        assert_eq!(
            app.drop_target(&l, other.cx(), other.y + 2.0),
            Some((1, false, other.y))
        );
        app.draw_all(&mut p, (860.0, 600.0), false, true, |_, _| {});
        app.fan_drag = None;
        app.choose(T::ChanProfile(0), 3);
        for i in [0, 4, 2] {
            assert_eq!(app.edit.profile_for(&app.edit.channels[i]).unwrap(), "Case");
            assert!(app.edit.channels[i].profile.is_none());
        }
        assert_eq!(app.edit.channels[4].min_duty, 38);
        assert_eq!(
            Config::from_toml_for_board(&app.edit.to_toml(), Some(board)).unwrap(),
            app.edit
        );
        app.group_with(4, 0);
        assert_eq!(app.edit.channels[4].profile.as_deref(), Some("Case"));
        app.assign_fan_profile(4, 1);
        assert_eq!(
            app.edit.fan_group(0).unwrap().profile.as_deref(),
            Some("Case")
        );
    }
}
