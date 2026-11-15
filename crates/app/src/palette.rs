//! Read-only resident palette state (single query input, result list, three verbs).

use rusqlite::Connection;

use tachyon_core::exit::Result;
use tachyon_core::query::{query_index, QueryFilter, QueryResultRow};

#[derive(Debug, Default)]
pub struct PaletteState {
    pub query: String,
    pub selected: usize,
    pub stale: bool,
    pub results: Vec<QueryResultRow>,
}

impl PaletteState {
    pub fn update_query(&mut self, conn: &Connection, text: &str, limit: usize) -> Result<()> {
        self.query = text.to_string();
        let resp = query_index(
            conn,
            text,
            &QueryFilter {
                limit,
                kind: None,
                root: None,
            },
        )?;
        self.stale = resp.stale;
        self.results = resp.results;
        self.selected = 0;
        Ok(())
    }

    pub fn selected_result(&self) -> Option<&QueryResultRow> {
        self.results.get(self.selected)
    }
}
