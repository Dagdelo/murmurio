use crate::*;
use rusqlite::{params_from_iter, types::Value};
use std::collections::HashMap;

const MAX_ROWS: usize = 100_000;

fn row_bytes(row: &Turn) -> usize {
    std::mem::size_of::<Turn>()
        + row.id.len()
        + row.source.len()
        + row.source_id.len()
        + row.language.len()
        + row.audio.len()
        + row.text.as_ref().map_or(0, String::len)
        + row.words.len() * std::mem::size_of::<Word>()
        + row.words.iter().map(|word| word.text.len()).sum::<usize>()
        + match &row.tab {
            Tab::Title { title } => title.len(),
            _ => 0,
        }
}

fn push(rows: &mut Vec<Turn>, bytes: &mut usize, row: Turn) -> Result<()> {
    *bytes += row_bytes(&row);
    ensure!(
        rows.len() < MAX_ROWS && *bytes <= 16 * 1024 * 1024,
        "narrow the requested range"
    );
    rows.push(row);
    Ok(())
}

impl Store {
    pub fn recent(&self, limit: usize) -> Result<Vec<Turn>> {
        self.available()?;
        ensure!(limit <= 500, "invalid row limit");
        let mut stmt = self.db.prepare(&format!(
            "SELECT {FIELDS},tab_data,NULL FROM visible WHERE text IS NOT NULL
            ORDER BY start_ms DESC,row_id DESC LIMIT ?1"
        ))?;
        let mut rows = stmt
            .query_map([limit as i64], turn)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    fn selected(&self, selection: &[Selection]) -> Result<Vec<Turn>> {
        self.available()?;
        ensure!(
            (1..=MAX_ROWS).contains(&selection.len()),
            "invalid selection"
        );
        let mut rows = Vec::new();
        let mut bytes = 0;
        let mut stmt = self.db.prepare(&format!(
            "SELECT {FIELDS},NULL,NULL FROM visible WHERE id=?1 AND revision=?2"
        ))?;
        let mut positions = HashMap::new();
        for s in selection {
            let (row, position) = stmt.query_row(params![s.id, s.revision], |r| {
                Ok((turn(r)?, r.get::<_, i64>(10)?))
            })?;
            ensure!(
                positions.insert(&s.id, position).is_none(),
                "duplicate selection"
            );
            push(&mut rows, &mut bytes, row)?;
        }
        rows.sort_unstable_by_key(|r| (r.start_ms, positions[&r.id]));
        Ok(rows)
    }

    pub fn preview(&self, selection: &[Selection]) -> Result<Preview> {
        let rows = self.selected(selection)?;
        let mut sources: Vec<_> = rows.iter().map(|r| r.source.clone()).collect();
        sources.sort();
        sources.dedup();
        Ok(Preview {
            count: rows.len(),
            clips: rows
                .iter()
                .filter(|r| !matches!(r.audio.as_str(), "none" | "expired"))
                .count(),
            start_ms: rows[0].start_ms,
            end_ms: rows.iter().map(|r| r.end_ms).max().unwrap(),
            sources,
        })
    }

    pub fn history(&mut self, search: &Search) -> Result<Page> {
        self.read_rows(search, None)
    }

    fn read_rows(&mut self, search: &Search, copy_after: Option<i64>) -> Result<Page> {
        let (generation, privacy, mutation) = self.versions()?;
        let (last_row, high_water): (i64, i64) = self.db.query_row(
            "SELECT (SELECT coalesce(max(row_id),0) FROM turns), high_water FROM meta",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut page = search.page.clone().unwrap_or_else(|| PageToken {
            generation: generation.clone(),
            privacy,
            mutation,
            last_row,
            high_water,
            before_ms: i64::MAX,
            before_row: i64::MAX,
        });
        ensure!(
            generation == page.generation
                && privacy == page.privacy
                && mutation == page.mutation
                && page.last_row <= last_row
                && page.high_water <= high_water,
            "stale page"
        );
        let details = if copy_after.is_some() {
            "NULL,NULL"
        } else {
            "tab_data,word_data"
        };
        let mut sql = format!(
            "SELECT {FIELDS},{details} FROM visible WHERE row_id<=? AND
            (start_ms,row_id)<(?,?) AND (final_seq IS NULL OR final_seq<=?)"
        );
        let mut values: Vec<Value> = vec![
            page.last_row.into(),
            page.before_ms.into(),
            page.before_row.into(),
            page.high_water.into(),
        ];
        if let Some(after) = copy_after {
            sql.push_str(" AND final_seq>? AND text IS NOT NULL");
            values.push(after.into());
        }
        if let Some(from) = search.from_ms {
            ensure!(
                search.to_ms.is_none_or(|to| to > from),
                "invalid time range"
            );
            sql.push_str(" AND end_ms>?");
            values.push(from.into());
        }
        if let Some(to) = search.to_ms {
            sql.push_str(" AND start_ms<?");
            values.push(to.into());
        }
        for (field, value) in [
            ("source", &search.source),
            ("source_id", &search.source_id),
            ("language", &search.language),
        ] {
            if let Some(v) = value {
                ensure!(!v.is_empty() && v.len() <= 512, "invalid filter");
                sql.push_str(&format!(" AND {field}=?"));
                values.push(v.clone().into());
            }
        }
        if let Some(title) = &search.tab {
            ensure!(valid_title(title), "invalid title filter");
            let literal = title
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_");
            sql.push_str(" AND json_extract(tab_data,'$.title') LIKE ? ESCAPE '!'");
            values.push(format!("%{literal}%").into());
        }
        if let Some(q) = search
            .query
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            ensure!(q.len() <= 512 && !q.contains('\0'), "invalid query");
            if q.contains(char::is_alphanumeric) {
                sql.push_str(" AND text IS NOT NULL AND row_id IN (SELECT rowid FROM words WHERE words MATCH ?)");
                values.push(format!("\"{}\"", q.replace('"', "\"\"")).into());
            } else {
                sql.push_str(" AND instr(text,?)>0");
                values.push(q.to_owned().into());
            }
        }
        sql.push_str(if copy_after.is_some() {
            " ORDER BY start_ms,row_id LIMIT 100001"
        } else {
            " ORDER BY start_ms DESC,row_id DESC LIMIT 101"
        });
        let start = Instant::now();
        self.db
            .progress_handler(5000, Some(move || start.elapsed() > Duration::from_secs(2)))?;
        let result = (|| {
            let mut stmt = self.db.prepare(&sql)?;
            let mut result = stmt.query(params_from_iter(values))?;
            let mut rows = Vec::new();
            let mut bytes = 0;
            let mut next = None;
            while let Some(r) = result.next()? {
                if copy_after.is_none() && rows.len() == 100 {
                    next = Some(page);
                    break;
                }
                let row = turn(r)?;
                page.before_ms = row.start_ms;
                page.before_row = r.get(10)?;
                push(&mut rows, &mut bytes, row)?;
            }
            Ok(Page { rows, next })
        })();
        self.db.progress_handler(0, None::<fn() -> bool>)?;
        result
    }

    pub fn copy(&mut self, request: &CopyRequest) -> Result<Snapshot> {
        let state = self.state()?;
        let scope = request.scope;
        let advance = matches!(scope, CopyScope::New | CopyScope::All);
        let rows = if scope == CopyScope::Selected {
            let rows = self.selected(&request.selected)?;
            ensure!(rows.iter().all(|r| r.text.is_some()), "missing text");
            rows
        } else {
            let mut filters = if advance {
                Search::default()
            } else {
                request.search.clone()
            };
            if scope == CopyScope::Source {
                ensure!(
                    filters.source.is_some() || filters.source_id.is_some(),
                    "missing source"
                );
            }
            filters.page = None;
            let after = if scope == CopyScope::New {
                state.cursor
            } else {
                0
            };
            self.read_rows(&filters, Some(after))?.rows
        };
        Ok(Snapshot {
            state,
            rows,
            advance,
        })
    }

    /// Bound membership in first-final order, then present the range in capture order.
    pub fn copy_range(&self, request: &CopyRequest, from_seq: Option<i64>) -> Result<Snapshot> {
        ensure!(
            matches!(request.scope, CopyScope::New | CopyScope::All),
            "invalid range scope"
        );
        let mut state = self.state()?;
        let first = from_seq.unwrap_or(if request.scope == CopyScope::New {
            state.cursor + 1
        } else {
            1
        });
        ensure!(
            first > 0 && first <= state.cursor + 1,
            "noncontiguous range"
        );
        let mut stmt=self.db.prepare(&format!(
            "SELECT {FIELDS},NULL,NULL FROM visible WHERE sequence BETWEEN ?1 AND ?2 AND text IS NOT NULL ORDER BY sequence LIMIT 50001"
        ))?;
        let mut items = stmt.query([first, state.high_water])?;
        let mut rows = Vec::new();
        let mut bytes = 0;
        while let Some(r) = items.next()? {
            let row = turn(r)?;
            bytes += row_bytes(&row);
            if bytes > 8 * 1024 * 1024 || rows.len() == 50_000 {
                state.high_water = r.get::<_, i64>(8)? - 1;
                break;
            }
            rows.push((r.get::<_, i64>(10)?, row));
        }
        state.unavailable = state.high_water - first + 1 - rows.len() as i64;
        rows.sort_unstable_by_key(|(position, r)| (r.start_ms, *position));
        Ok(Snapshot {
            state,
            rows: rows.into_iter().map(|(_, row)| row).collect(),
            advance: true,
        })
    }

    /// Pass the server's snapshot after its final part was acknowledged.
    pub fn advance(&mut self, state: &State) -> Result<i64> {
        self.available()?;
        Ok(self.db.query_row(
            "UPDATE meta SET cursor=max(cursor,?1),
                unavailable=unavailable-max(0,?1-cursor)+(
                    SELECT count(*) FROM visible WHERE sequence>meta.cursor AND sequence<=?1 AND text IS NOT NULL
                )
            WHERE generation=?2 AND privacy=?3 AND mutation=?4 AND high_water>=?1 RETURNING cursor",
            params![
                state.high_water,
                state.generation,
                state.privacy,
                state.mutation
            ],
            |r| r.get(0),
        )?)
    }
}
