use super::*;
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Staged,
    Mounting,
    Offering,
    Publishing,
    Streaming,
}
impl Actor {
    pub(super) fn finder_start(&mut self) {
        let Some(r) = self.rx.as_mut() else { return };
        if r.stream.portal().is_empty() {
            return;
        }
        r.phase = Phase::Mounting;
        if !r.finder {
            self.finder_fallback();
            return;
        }
        if self.portal.is_none() {
            self.portal = portal::Portal::start(
                &self.helper.with_file_name("tb-file-portal"),
                &self.spool,
                self.queue.clone(),
            )
            .ok();
        }
        if self.portal.is_none() {
            self.finder_fallback()
        } else {
            self.finder_offer()
        }
    }
    fn finder_offer(&mut self) {
        let (Some(p), Some(r)) = (&self.portal, &mut self.rx) else {
            return;
        };
        if r.phase != Phase::Mounting || p.mount.is_none() {
            return;
        }
        r.phase = Phase::Offering;
        let offer = json!({
            "op": "offer",
            "id": format!("{:x}", r.id),
            "stage": r.stream.stage.file_name().and_then(|name| name.to_str()),
            "files": r.stream.portal()
        });
        if !p.send(offer) {
            self.finder_fallback()
        }
    }
    pub(super) fn finder_fallback(&mut self) {
        let Some(r) = self.rx.as_mut() else { return };
        if matches!(r.phase, Phase::Staged | Phase::Streaming) {
            return;
        }
        r.phase = Phase::Staged;
        r.applying = false;
        if let Some(p) = &self.portal {
            let _ = p.send(json!({"op":"fail","id":format!("{:x}",r.id)}));
        }
        (self.hooks.control)(Control::StreamReady { id: r.id });
    }
    pub(super) fn portal_event(&mut self, process: u32, event: portal::Message) {
        if self.portal.as_ref().is_none_or(|p| p.process != process) {
            return;
        }
        match event {
            portal::Message::Ready { mount } if mount.is_absolute() => {
                self.portal.as_mut().unwrap().mount = Some(mount);
                self.finder_offer()
            }
            portal::Message::Unavailable => {
                self.portal = None;
                match self.rx.as_ref().map(|r| r.phase) {
                    Some(Phase::Streaming) => self.cancel_rx(true),
                    Some(Phase::Publishing) => self.cancel_rx(true),
                    _ => self.finder_fallback(),
                }
            }
            portal::Message::Cancel { id } | portal::Message::Failed { id } => {
                if let Some(r) = &self.rx {
                    if id != format!("{:x}", r.id) {
                        return;
                    }
                    match r.phase {
                        Phase::Staged => (),
                        Phase::Mounting | Phase::Offering => self.finder_fallback(),
                        _ => self.cancel_rx(true),
                    }
                }
            }
            portal::Message::Offered { id, paths } => {
                let Some(r) = self.rx.as_ref() else { return };
                if r.phase != Phase::Offering || id != format!("{:x}", r.id) {
                    return;
                }
                let Some(mount) = self.portal.as_ref().and_then(|p| p.mount.as_ref()) else {
                    return;
                };
                let expected = r
                    .stream
                    .portal()
                    .iter()
                    .map(|f| mount.join(&id).join(&f.relative))
                    .collect::<Vec<_>>();
                if paths != expected
                    || fs::write(
                        r.stream.stage.join("portal.json"),
                        serde_json::to_vec(&paths).unwrap(),
                    )
                    .is_err()
                {
                    self.finder_fallback();
                    return;
                }
                if !self.valid(r) {
                    self.cancel_rx(true);
                    return;
                }
                let r = self.rx.as_mut().unwrap();
                let dir = r.stream.stage.clone();
                if fs::write(dir.join("active"), []).is_err() {
                    self.finder_fallback();
                    return;
                }
                r.phase = Phase::Publishing;
                r.applying = true;
                let (helper, id, revision, target, queue) = (
                    self.helper.clone(),
                    r.id,
                    r.revision,
                    r.target.clone(),
                    self.queue.clone(),
                );
                thread::spawn(move || {
                    let status = apply(
                        &helper,
                        &dir,
                        id,
                        revision,
                        &target,
                        &queue,
                        WriteMode::Portal,
                    )
                    .ok();
                    queue.push(Event::PortalPublished(id, status));
                });
            }
            _ => (),
        }
    }
    pub(super) fn portal_published(&mut self, id: u64, value: Option<Info>) {
        let Some(r) = self.rx.as_ref() else { return };
        if r.id != id || r.phase != Phase::Publishing {
            return;
        }
        if !self.valid(r) {
            self.cancel_rx(true);
            return;
        }
        let Some(i) = value.filter(|i| i.owned && i.target == r.target) else {
            self.finder_fallback();
            return;
        };
        if self.local.as_ref().is_some_and(|l| l.revision > i.revision) {
            self.cancel_rx(true);
            return;
        }
        let r = self.rx.as_mut().unwrap();
        r.phase = Phase::Streaming;
        r.applying = false;
        r.revision = i.revision;
        let token = r.token;
        self.imported = Some((self.stamp.1, r.source, i.revision));
        self.local = Some(i);
        self.update_route();
        // Publish the URLs and initiate Finder's single native paste before releasing bytes.
        (self.hooks.replay)(token);
        (self.hooks.control)(Control::StreamReady { id });
    }
    pub(super) fn prefix(&mut self, force: bool, prefix: Option<(String, u64)>) {
        let Some(r) = self.rx.as_mut() else { return };
        if r.phase != Phase::Streaming {
            return;
        }
        let Some((path, bytes)) = prefix else { return };
        if !force && r.published != 0 && bytes.saturating_sub(r.published) < 1024 * 1024 {
            return;
        }
        r.published = bytes;
        if self.portal.as_ref().is_none_or(|p| {
            !p.send(
                json!({"op":"verified","id":format!("{:x}",r.id),"relative":path,"bytes":bytes}),
            )
        }) {
            self.cancel_rx(true)
        }
    }
    pub(super) fn finish_finder(&mut self) {
        let r = self.rx.as_ref().unwrap();
        let hex = format!("{:x}", r.id);
        if self
            .portal
            .as_ref()
            .is_none_or(|p| !p.send(json!({"op":"complete","id":hex})))
        {
            self.cancel_rx(true);
            return;
        }
        let r = self.rx.take().unwrap();
        let dir = r.stream.stage;
        let _ = fs::write(dir.join("committed"), []);
        // Repeated native pastes can use durable local URLs. The original Finder
        // request keeps its WebDAV lease until its reader has finished.
        let (helper, queue, site, revision) = (
            self.helper.clone(),
            self.queue.clone(),
            self.stamp.1,
            r.revision,
        );
        thread::spawn(move || {
            let out = Command::new(helper)
                .arg("promote")
                .arg(&dir)
                .arg(revision.to_string())
                .output()
                .ok()
                .filter(|p| p.status.success())
                .and_then(|o| serde_json::from_slice(&o.stdout).ok());
            queue.push(Event::Promoted(r.id, site, r.source, out));
        });
    }
}
