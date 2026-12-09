use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use beca_core::{NotificationAction, NotificationItem, NotificationUrgency, OsdPayload};

#[derive(Debug, Clone, Default)]
pub struct NotifyState {
    inner: Arc<Mutex<Inner>>,
}

#[derive(Debug, Default)]
struct Inner {
    next_id: u32,
    active: Vec<NotificationItem>,
    history: VecDeque<NotificationItem>,
    dnd: bool,
    max_history: usize,
    max_visible: usize,
}

impl NotifyState {
    pub fn new(max_visible: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                next_id: 1,
                active: Vec::new(),
                history: VecDeque::new(),
                dnd: false,
                max_history: 50,
                max_visible: max_visible.max(1),
            })),
        }
    }

    pub fn set_dnd(&self, mode: &str) -> bool {
        let mut g = self.inner.lock().unwrap();
        g.dnd = match mode {
            "on" | "true" | "1" => true,
            "off" | "false" | "0" => false,
            _ => !g.dnd,
        };
        g.dnd
    }

    pub fn dnd(&self) -> bool {
        self.inner.lock().unwrap().dnd
    }

    pub fn push_notification(
        &self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<NotificationAction>,
        urgency: NotificationUrgency,
        expire_timeout_ms: u32,
    ) -> (NotificationItem, bool) {
        let mut g = self.inner.lock().unwrap();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        if replaces_id > 0 {
            if let Some(item) = g.active.iter_mut().find(|n| n.id == replaces_id) {
                item.app_name = app_name;
                item.app_icon = app_icon;
                item.summary = summary;
                item.body = body;
                item.actions = actions;
                item.urgency = urgency;
                item.timestamp = now;
                item.expire_timeout_ms = expire_timeout_ms;
                let item = item.clone();
                return (item, true);
            }
        }
        let id = g.next_id.max(1);
        g.next_id = id.saturating_add(1);
        let item = NotificationItem {
            id,
            app_name,
            app_icon,
            summary,
            body,
            actions,
            urgency,
            timestamp: now,
            expire_timeout_ms,
        };
        g.history.push_front(item.clone());
        while g.history.len() > g.max_history {
            g.history.pop_back();
        }
        g.active.insert(0, item.clone());
        while g.active.len() > g.max_visible {
            g.active.pop();
        }
        (item, false)
    }

    pub fn dismiss(&self, id: u32) -> Option<NotificationItem> {
        let mut g = self.inner.lock().unwrap();
        let pos = g.active.iter().position(|n| n.id == id)?;
        Some(g.active.remove(pos))
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        g.active.clear();
    }

    pub fn active(&self) -> Vec<NotificationItem> {
        self.inner.lock().unwrap().active.clone()
    }

    pub fn history(&self) -> Vec<NotificationItem> {
        self.inner.lock().unwrap().history.iter().cloned().collect()
    }

    pub fn should_show_popup(&self, urgency: NotificationUrgency) -> bool {
        let g = self.inner.lock().unwrap();
        !g.dnd || urgency == NotificationUrgency::Critical
    }
}

pub fn parse_actions(raw: Vec<String>) -> Vec<NotificationAction> {
    let mut out = Vec::new();
    let mut it = raw.into_iter();
    while let Some(id) = it.next() {
        let label = it.next().unwrap_or_else(|| id.clone());
        out.push(NotificationAction { id, label });
    }
    out
}

pub fn urgency_from_hints(
    hints: &HashMap<String, zbus::zvariant::Value<'_>>,
) -> NotificationUrgency {
    match hints.get("urgency") {
        Some(zbus::zvariant::Value::U8(v)) => NotificationUrgency::from_dbus(*v),
        Some(zbus::zvariant::Value::I32(v)) => NotificationUrgency::from_dbus(*v as u8),
        Some(zbus::zvariant::Value::U32(v)) => NotificationUrgency::from_dbus(*v as u8),
        _ => NotificationUrgency::Normal,
    }
}

pub fn expire_timeout(
    hint_timeout: i32,
    urgency: NotificationUrgency,
    default_ms: u32,
    critical_ms: u32,
) -> u32 {
    if hint_timeout > 0 {
        return hint_timeout as u32;
    }
    if hint_timeout == 0 {
        // spec: 0 means never expire? depends; treat as persistent
        return 0;
    }
    match urgency {
        NotificationUrgency::Critical => critical_ms,
        _ => default_ms,
    }
}

#[derive(Debug, Clone, Default)]
pub struct OsdState {
    pub payload: Option<OsdPayload>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn replace_updates_existing_and_preserves_id() {
        let st = NotifyState::new(3);
        let (a, replaced) = st.push_notification(
            "app".into(),
            0,
            "".into(),
            "s1".into(),
            "b1".into(),
            vec![],
            NotificationUrgency::Normal,
            1000,
        );
        assert!(!replaced);
        let (b, replaced2) = st.push_notification(
            "app2".into(),
            a.id,
            "icon".into(),
            "s2".into(),
            "b2".into(),
            vec![],
            NotificationUrgency::Critical,
            2000,
        );
        assert!(replaced2);
        assert_eq!(b.id, a.id);
        let active = st.active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].summary, "s2");
        assert_eq!(active[0].urgency, NotificationUrgency::Critical);
    }

    #[test]
    fn dnd_suppresses_normal_but_allows_critical_and_records_history() {
        let st = NotifyState::new(3);
        assert!(!st.dnd());
        st.set_dnd("on");
        assert!(st.dnd());
        assert!(!st.should_show_popup(NotificationUrgency::Low));
        assert!(!st.should_show_popup(NotificationUrgency::Normal));
        assert!(st.should_show_popup(NotificationUrgency::Critical));

        let _ = st.push_notification(
            "a".into(),
            0,
            "".into(),
            "n".into(),
            "".into(),
            vec![],
            NotificationUrgency::Normal,
            0,
        );
        let _ = st.push_notification(
            "a".into(),
            0,
            "".into(),
            "c".into(),
            "".into(),
            vec![],
            NotificationUrgency::Critical,
            0,
        );
        // history records both even when DND would suppress popup decision
        assert_eq!(st.history().len(), 2);
        assert_eq!(st.active().len(), 2);
    }

    #[test]
    fn ring_buffer_limits_active_and_history() {
        let st = NotifyState::new(2);
        for i in 0..5 {
            st.push_notification(
                "a".into(),
                0,
                "".into(),
                format!("s{i}"),
                "".into(),
                vec![],
                NotificationUrgency::Normal,
                0,
            );
        }
        let active = st.active();
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].summary, "s4");
        assert_eq!(active[1].summary, "s3");
        let hist = st.history();
        assert_eq!(hist.len(), 5);
        assert_eq!(hist[0].summary, "s4");
    }

    #[test]
    fn dismiss_and_clear() {
        let st = NotifyState::new(3);
        let (a, _) = st.push_notification(
            "a".into(),
            0,
            "".into(),
            "s".into(),
            "".into(),
            vec![],
            NotificationUrgency::Normal,
            0,
        );
        assert!(st.dismiss(a.id).is_some());
        assert!(st.active().is_empty());
        st.push_notification(
            "a".into(),
            0,
            "".into(),
            "s2".into(),
            "".into(),
            vec![],
            NotificationUrgency::Normal,
            0,
        );
        st.clear();
        assert!(st.active().is_empty());
        assert_eq!(st.history().len(), 2); // history preserved
    }

    #[test]
    fn parse_actions_pairs_ids_and_labels() {
        let actions = parse_actions(vec![
            "default".into(),
            "Open".into(),
            "dismiss".into(),
            "Dismiss".into(),
        ]);
        assert_eq!(actions.len(), 2);
        assert_eq!(actions[0].id, "default");
        assert_eq!(actions[0].label, "Open");
        assert_eq!(actions[1].id, "dismiss");
    }

    #[test]
    fn urgency_from_hints_reads_u8() {
        let mut hints: HashMap<String, zbus::zvariant::Value<'_>> = HashMap::new();
        hints.insert("urgency".to_string(), zbus::zvariant::Value::U8(2));
        assert_eq!(urgency_from_hints(&hints), NotificationUrgency::Critical);
        hints.insert("urgency".to_string(), zbus::zvariant::Value::U8(0));
        assert_eq!(urgency_from_hints(&hints), NotificationUrgency::Low);
    }

    #[test]
    fn expire_timeout_policy() {
        assert_eq!(
            expire_timeout(1234, NotificationUrgency::Normal, 5000, 0),
            1234
        );
        assert_eq!(expire_timeout(0, NotificationUrgency::Normal, 5000, 0), 0);
        assert_eq!(
            expire_timeout(-1, NotificationUrgency::Normal, 5000, 0),
            5000
        );
        assert_eq!(
            expire_timeout(-1, NotificationUrgency::Critical, 5000, 0),
            0
        );
    }
}
