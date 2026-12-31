//! Peer chat room commands, networking updates, and stage rendering.
use super::*;

impl App {
    pub(super) fn peer_name(&self) -> String {
        self.profile
            .as_ref()
            .ok()
            .map(|profile| profile.name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or("pitty")
            .chars()
            .take(40)
            .collect()
    }
    pub(super) fn peer_connected(&self) -> bool {
        self.peer
            .as_ref()
            .is_some_and(crate::peer::Link::is_connected)
    }
    pub(super) fn ensure_peer(&self) -> Result<(), String> {
        if self.peer_connected() {
            Ok(())
        } else {
            Err("Host or join a room first. /peer host starts one; /peer join ROOM walks in. Nothing is stored on a server.".into())
        }
    }
    pub(super) fn begin_peer(&mut self, link: crate::peer::Link, status: String) {
        self.peer = Some(link);
        self.peer_room = None;
        self.peer_open = true;
        self.peer_art = false;
        self.panel = None;
        self.agents_view = false;
        self.status = status;
    }
    pub(super) fn peer_shutdown(&mut self) {
        self.peer_open = false;
        self.peer_art = false;
        self.peer_room = None;
        if let Some(link) = self.peer.take() {
            drop(link);
        }
    }
    pub(super) fn peer_command(&mut self, arg: &str) -> Result<(), String> {
        let arg = arg.trim();
        let (verb, rest) = if arg.is_empty() {
            ("", "")
        } else {
            arg.split_once(char::is_whitespace).unwrap_or((arg, ""))
        };
        let rest = rest.trim();
        match verb {
            "" => self.open_peer(),
            "host" => self.host_peer(rest),
            "join" => self.join_peer(rest),
            "leave" => {
                if self.peer.is_none() && !self.peer_open {
                    self.status = "No peer room. Nothing is stored on a server.".into();
                    return Ok(());
                }
                self.peer_shutdown();
                self.status = "Left the room. Nothing was stored.".into();
                Ok(())
            }
            "art" if rest.is_empty() => {
                self.ensure_peer()?;
                self.peer_open = true;
                self.peer_art = true;
                self.panel = None;
                self.input.clear();
                self.status = "ASCII art · Alt+Enter newline · Enter places · Esc cancels".into();
                Ok(())
            }
            "art" => {
                self.ensure_peer()?;
                let rows = crate::peer::builtin(rest).ok_or_else(|| {
                    "Use /peer art, or /peer art cat, ship, crab, or spark.".to_string()
                })?;
                let name = rest.to_ascii_lowercase();
                self.peer
                    .as_ref()
                    .ok_or_else(|| {
                        "Host or join a room first. Nothing is stored on a server.".to_string()
                    })?
                    .place(&name, rows)?;
                self.peer_open = true;
                self.peer_art = false;
                self.panel = None;
                self.status = format!("Shared {name}. Arrows move it when the draft is empty.");
                Ok(())
            }
            "move" => {
                self.ensure_peer()?;
                let (dx, dy) = crate::peer::direction(rest).ok_or_else(|| {
                    "Use /peer move left, right, up, down, h, j, k, or l.".to_string()
                })?;
                self.nudge_selected(dx, dy)?;
                Ok(())
            }
            "pick" => self.pick_peer(rest),
            _ => Err("Use /peer, /peer host, /peer join ROOM, /peer art, /peer move, /peer pick N, or /peer leave.".into()),
        }
    }
    pub(super) fn open_peer(&mut self) -> Result<(), String> {
        if self.peer.as_ref().is_some_and(|link| !link.is_finished()) {
            self.peer_open = true;
            self.peer_art = false;
            self.panel = None;
            self.status = "Peer room open. Nothing is stored on a server.".into();
            return Ok(());
        }
        let link = crate::peer::Link::discover(&self.peer_name())?;
        self.begin_peer(
            link,
            "Listening for nearby Pitty terminals. Nothing is stored on a server.".into(),
        );
        Ok(())
    }
    pub(super) fn host_peer(&mut self, rest: &str) -> Result<(), String> {
        if self
            .peer
            .as_ref()
            .is_some_and(|link| link.is_connected() && link.role() == crate::peer::RoleKind::Host)
        {
            self.peer_open = true;
            self.peer_art = false;
            self.panel = None;
            if let Some(link) = self.peer.as_ref() {
                self.status = peer_host_status(link);
            }
            return Ok(());
        }
        if self.peer_connected() {
            return Err("Leave this room first with /peer leave.".into());
        }
        let link = crate::peer::Link::host(&self.peer_name(), rest)?;
        let status = peer_host_status(&link);
        self.begin_peer(link, status);
        Ok(())
    }
    pub(super) fn join_peer(&mut self, rest: &str) -> Result<(), String> {
        if rest.is_empty() {
            return Err("Use /peer join ROOM.".into());
        }
        if self.peer_connected() {
            return Err("Leave this room first with /peer leave.".into());
        }
        if rest.chars().all(|ch| ch.is_ascii_digit()) {
            let number: u16 = rest
                .parse()
                .map_err(|_| "Use a room number from 1 to 999.".to_string())?;
            let addr = self
                .peer_room
                .as_ref()
                .and_then(|room| {
                    room.nearby
                        .iter()
                        .find(|near| near.number == number)
                        .map(|near| near.address.clone())
                })
                .map(Ok)
                .unwrap_or_else(|| crate::peer::locate_room(number))?;
            let link = crate::peer::Link::join_room(&self.peer_name(), &addr, number)
                .map_err(|_| format!("Cannot join room {number}."))?;
            self.begin_peer(
                link,
                format!("Joined room {number}. Nothing is stored on a server."),
            );
            return Ok(());
        }
        if rest.contains(':') {
            let link = crate::peer::Link::join(&self.peer_name(), rest)
                .map_err(|_| "Cannot join that room.".to_string())?;
            self.begin_peer(
                link,
                "Joined the room. Nothing is stored on a server.".into(),
            );
            return Ok(());
        }
        Err("Use /peer join ROOM.".into())
    }
    pub(super) fn pick_peer(&mut self, rest: &str) -> Result<(), String> {
        self.ensure_peer()?;
        let number: usize = rest
            .parse()
            .map_err(|_| "Use /peer pick N from the drawing list.".to_string())?;
        let id = self
            .peer_room
            .as_ref()
            .and_then(|room| room.arts.get(number.wrapping_sub(1)))
            .map(|art| art.id)
            .ok_or_else(|| "That drawing is not in the room.".to_string())?;
        if let Some(room) = &mut self.peer_room {
            room.selected = Some(id);
        }
        if let Some(link) = self.peer.as_ref() {
            link.pick(id)?;
        }
        self.peer_open = true;
        self.status = format!("Selected drawing {number}. Arrows move it.");
        Ok(())
    }
    pub(super) fn nudge_selected(&mut self, dx: i16, dy: i16) -> Result<(), String> {
        let id = self
            .peer_room
            .as_ref()
            .and_then(|room| room.selected)
            .ok_or_else(|| "Pick a drawing with /peer pick N.".to_string())?;
        let sent = self.peer.as_ref().map(|link| link.nudge(id, dx, dy));
        match sent {
            Some(Ok(())) => {}
            Some(Err(error)) => return Err(error),
            None => {
                return Err("Host or join a room first. Nothing is stored on a server.".into());
            }
        }
        if let Some(room) = &mut self.peer_room
            && let Some(index) = room.arts.iter().position(|art| art.id == id)
        {
            let (x, y) = crate::peer::nudge(room.arts[index].x, room.arts[index].y, dx, dy);
            let mut art = room.arts.remove(index);
            art.x = x;
            art.y = y;
            room.arts.push(art);
        }
        self.peer_open = true;
        Ok(())
    }
    pub(super) fn place_peer_art(&mut self, text: &str) {
        let rows: Vec<String> = text.split('\n').map(str::to_string).collect();
        match crate::peer::prepare_rows(&rows) {
            Ok(rows) => {
                let placed = self.peer.as_ref().map(|link| link.place("art", rows));
                match placed {
                    Some(Ok(())) => {
                        self.input.clear();
                        self.peer_art = false;
                        self.peer_open = true;
                        self.status = "Placed. Arrows move it when the draft is empty.".into();
                    }
                    Some(Err(error)) => self.status = error,
                    None => {
                        self.status = "Host or join a room before sharing art.".into();
                    }
                }
            }
            Err(error) => self.status = error,
        }
    }
    pub(super) fn say_to_peer(&mut self, text: &str) {
        if !self.attachments.is_empty() {
            self.status =
                "Peer chat sends text only. /detach files before messaging the room.".into();
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        match self.peer.as_ref().map(|link| link.say(text)) {
            Some(Ok(())) => {
                self.input.clear();
                self.peer_open = true;
                self.status = "Sent to the room.".into();
            }
            Some(Err(error)) => self.status = error,
            None => {
                self.status = "Host or join a room first. Nothing is stored on a server.".into();
            }
        }
    }
    pub(super) fn peer_arrows(&self) -> bool {
        self.peer_open
            && !self.peer_art
            && self.input.is_empty()
            && self.panel.is_none()
            && self.picker.is_none()
            && self.suggestions().is_empty()
            && self.peer_connected()
            && self
                .peer_room
                .as_ref()
                .is_some_and(|room| room.connected() && room.selected.is_some())
    }
    pub(super) fn receive_peer(&mut self) -> bool {
        let Some(link) = self.peer.as_ref() else {
            return false;
        };
        let update = link.poll();
        if update.room.is_none() && update.notes.is_empty() {
            return false;
        }
        let was_closed = self.peer_room.as_ref().is_some_and(|room| room.closed);
        let mut hidden_say = None;
        if let Some(room) = update.room {
            let previous = self.peer_room.as_ref().and_then(|existing| {
                existing
                    .says
                    .last()
                    .map(|say| (say.by.clone(), say.text.clone()))
            });
            let latest = room
                .says
                .last()
                .map(|say| (say.by.clone(), say.text.clone()));
            if !self.peer_open && latest != previous {
                hidden_say = latest;
            }
            let closed = room.closed;
            self.peer_room = Some(room);
            if closed && !was_closed && update.notes.is_empty() {
                self.status = "The host left. The room ended.".into();
            }
        }
        if let Some(note) = update.notes.last() {
            self.status = note.clone();
        } else if let Some((by, text)) = hidden_say {
            let preview: String = text.chars().take(80).collect();
            self.status = format!("Peer · {by}: {preview} — /peer opens the room");
        }
        true
    }
    pub(super) fn draw_peer(
        &self,
        frame: &mut Frame,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        colors: &Colors,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        frame.text(
            x,
            y,
            "PEER · nothing is stored on a server",
            colors.accent,
            w,
        );
        let Some(room) = self.peer_room.as_ref() else {
            if h > 2 {
                frame.text(x, y + 2, "Opening the room…", colors.muted, w);
            }
            return;
        };
        if h == 1 {
            return;
        }
        let people = if room.peers.len() <= 1 {
            "Just you".to_string()
        } else {
            format!("With {}", room.peers.join(", "))
        };
        let mut row = 1;
        if room.number > 0 || room.connected() {
            let heading = if room.number > 0 {
                format!("Room {} · {people}", room.number)
            } else {
                people
            };
            frame.text(x, y + row, &heading, colors.muted, w);
            row += 1;
        }
        if row >= h {
            return;
        }
        if room.connected() {
            if room.peers.len() <= 1 && room.number > 0 {
                frame.text(
                    x,
                    y + row,
                    &format!("Another Pitty joins with /peer join {}", room.number),
                    colors.base,
                    w,
                );
                row += 1;
            }
            let ink = Self::ink_rows(&crate::peer::canvas(&room.arts));
            let min_chat = if room.says.is_empty() {
                1
            } else {
                room.says.len().clamp(1, 6)
            };
            let art_budget = h.saturating_sub(row + min_chat + 1);
            let art_show = if room.arts.is_empty() {
                0
            } else {
                ink.len().min(6).min(art_budget.saturating_sub(1))
            };
            let art_block = if room.arts.is_empty() || art_show == 0 {
                0
            } else {
                1 + art_show
            };
            let chat_rows = h.saturating_sub(row + art_block);
            Self::draw_peer_says(frame, x, y + row, w, chat_rows, room, colors);
            row += chat_rows;
            if art_block > 0 && row < h {
                let listing = room
                    .arts
                    .iter()
                    .enumerate()
                    .map(|(index, art)| {
                        let mark = if room.selected == Some(art.id) {
                            "›"
                        } else {
                            " "
                        };
                        format!("{mark}{} {} ({},{})", index + 1, art.name, art.x, art.y)
                    })
                    .collect::<Vec<_>>()
                    .join("  ");
                frame.text(x, y + row, &listing, colors.muted, w);
                row += 1;
                let rainbow = if self.dark() {
                    [
                        (255, 117, 131),
                        (255, 181, 91),
                        (178, 215, 85),
                        (95, 190, 255),
                        (198, 149, 255),
                    ]
                } else {
                    [
                        (191, 41, 58),
                        (164, 82, 5),
                        (49, 125, 56),
                        (33, 100, 178),
                        (133, 57, 164),
                    ]
                };
                let start = ink.len().saturating_sub(art_show);
                for (index, line) in ink.iter().skip(start).take(art_show).enumerate() {
                    if row + index >= h {
                        break;
                    }
                    frame.text(
                        x,
                        y + row + index,
                        line,
                        Style::new(Some(rainbow[index % 5]), colors.base.bg, true),
                        w,
                    );
                }
            }
            return;
        }
        frame.text(x, y + row, "Rooms", colors.accent, w);
        row += 1;
        if room.nearby.is_empty() {
            let hint = if room.discovery {
                "None yet. /peer host starts a room. /peer join ROOM walks in."
            } else {
                "Nearby rooms are not visible. /peer host starts one. /peer join ROOM walks in."
            };
            if row < h {
                frame.text(x, y + row, hint, colors.muted, w);
            }
            return;
        }
        for (index, near) in room.nearby.iter().enumerate() {
            if row + index >= h {
                break;
            }
            frame.text(
                x,
                y + row + index,
                &format!("  {}  {}", near.number, near.name),
                colors.base,
                w,
            );
        }
    }
    pub(super) fn ink_rows(stage: &[String]) -> Vec<String> {
        let Some(start) = stage.iter().position(|line| !line.trim().is_empty()) else {
            return Vec::new();
        };
        let end = stage
            .iter()
            .rposition(|line| !line.trim().is_empty())
            .unwrap_or(start);
        stage[start..=end].to_vec()
    }
    pub(super) fn draw_peer_says(
        frame: &mut Frame,
        x: usize,
        y: usize,
        w: usize,
        rows: usize,
        room: &crate::peer::Room,
        colors: &Colors,
    ) {
        if rows == 0 || w == 0 {
            return;
        }
        if room.says.is_empty() {
            frame.text(
                x,
                y,
                "No messages yet. Type below and press Enter.",
                colors.muted,
                w,
            );
            return;
        }
        let mut lines: Vec<(Style, String, Style, String)> = Vec::new();
        for say in &room.says {
            let style = if say.by == "room" {
                colors.muted
            } else {
                colors.accent
            };
            let prefix = format!("{} · ", say.by);
            let prefix_w = width(&prefix);
            let body_w = w.saturating_sub(prefix_w).max(1);
            let wrapped = wrap(&say.text, body_w);
            let first = wrapped.first().map(String::as_str).unwrap_or("");
            lines.push((style, prefix, colors.base, first.to_string()));
            for extra in wrapped.iter().skip(1) {
                lines.push((
                    colors.base,
                    " ".repeat(prefix_w.min(w)),
                    colors.base,
                    extra.clone(),
                ));
            }
        }
        let start = lines.len().saturating_sub(rows);
        for (index, (name_style, prefix, body_style, body)) in lines.iter().skip(start).enumerate()
        {
            frame.text(x, y + index, prefix, *name_style, w);
            let prefix_w = width(prefix);
            if prefix_w < w {
                frame.text(x + prefix_w, y + index, body, *body_style, w - prefix_w);
            }
        }
    }
}

pub(super) fn peer_host_status(link: &crate::peer::Link) -> String {
    if link.room_number() > 0 {
        format!(
            "Hosting room {}. Nothing is stored on a server.",
            link.room_number()
        )
    } else {
        "Hosting. Nothing is stored on a server.".into()
    }
}
