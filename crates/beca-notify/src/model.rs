pub use beca_core::{NotificationAction, NotificationItem, NotificationUrgency, OsdPayload};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type")]
pub enum NotifyCtlCommand {
    #[serde(rename = "show")]
    Show { item: NotificationItem },
    #[serde(rename = "replace")]
    Replace { item: NotificationItem },
    #[serde(rename = "dismiss")]
    Dismiss { id: u32 },
    #[serde(rename = "clear")]
    Clear,
    #[serde(rename = "dnd")]
    Dnd { mode: String },
    #[serde(rename = "osd")]
    Osd { payload: OsdPayload },
    #[serde(rename = "history")]
    History,
    #[serde(rename = "status")]
    Status,
    #[serde(rename = "hide")]
    Hide,
    #[serde(rename = "quit")]
    Quit,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct NotifyUiState {
    pub items: Vec<NotificationItem>,
    pub dnd: bool,
}
