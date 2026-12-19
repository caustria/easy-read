use crate::state::StateStore;

#[derive(serde::Serialize)]
pub struct GetStateResponse {
    #[serde(flatten)]
    pub state: crate::state::AppState,
    pub state_recovered: bool,
    pub state_writes_blocked: bool,
}

#[tauri::command]
pub fn get_state(state: tauri::State<'_, StateStore>) -> GetStateResponse {
    GetStateResponse {
        state: (*state.read()).clone(),
        state_recovered: state.state_recovered,
        state_writes_blocked: state.writes_blocked,
    }
}

#[tauri::command]
pub async fn save_preference(
    state: tauri::State<'_, StateStore>,
    key: String,
    value: String,
) -> Result<(), String> {
    state.update(|s| {
        let changed = match key.as_str() {
            "font_size" => {
                let next = value
                    .parse::<f32>()
                    .ok()
                    .filter(|number| number.is_finite());
                if s.preferences.font_size == next {
                    false
                } else {
                    s.preferences.font_size = next;
                    true
                }
            }
            "theme" => {
                let next = Some(value);
                if s.preferences.theme == next {
                    false
                } else {
                    s.preferences.theme = next;
                    true
                }
            }
            "font_family" => {
                let next = Some(value);
                if s.preferences.font_family == next {
                    false
                } else {
                    s.preferences.font_family = next;
                    true
                }
            }
            "line_height" => {
                let next = value
                    .parse::<f32>()
                    .ok()
                    .filter(|number| number.is_finite());
                if s.preferences.line_height == next {
                    false
                } else {
                    s.preferences.line_height = next;
                    true
                }
            }
            "text_align" => {
                let next = Some(value);
                if s.preferences.text_align == next {
                    false
                } else {
                    s.preferences.text_align = next;
                    true
                }
            }
            "reader_mode" => {
                let next = match value.as_str() {
                    "scroll" => Some(String::from("scroll")),
                    _ => Some(String::from("paginated")),
                };
                if s.preferences.reader_mode == next {
                    false
                } else {
                    s.preferences.reader_mode = next;
                    true
                }
            }
            _ => false,
        };
        if !changed {
            return Ok(((), false));
        }
        Ok(((), true))
    })
}

#[tauri::command]
pub async fn clear_last_opened(state: tauri::State<'_, StateStore>) -> Result<(), String> {
    state.update(|s| {
        if s.last_opened.is_none() {
            return Ok(((), false));
        }
        s.last_opened = None;
        Ok(((), true))
    })
}
