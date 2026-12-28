//! Only controls read from the attached device are visible. Values are integers on the wire.
//! A choice uses the index in its row, a switch uses 0 or 1.

use nori_plugin_sdk::types::Value;
use nori_plugin_sdk::{Row, RowKind};

#[derive(Clone, Copy)]
pub struct Control {
    pub row: Row,
    pub writable: bool,
    scale: i32,
}

impl Control {
    const fn new(row: Row) -> Self {
        Self { row, writable: true, scale: 1 }
    }

    pub const fn level(id: &'static str, min: i32, max: i32) -> Self {
        Self::new(Row::level(id, min as f64, max as f64, 1., min as f64))
    }

    pub const fn choice(id: &'static str, options: &'static [&'static str]) -> Self {
        Self::new(Row::choice(id, options, 0))
    }

    pub const fn toggle(id: &'static str) -> Self {
        Self::new(Row::switch(id, false))
    }

    pub const fn readonly(self) -> Self {
        Self { writable: false, ..self }
    }

    pub const fn tenths(self) -> Self {
        let min = self.row.min.unwrap() / 10.;
        let max = self.row.max.unwrap() / 10.;
        Self { scale: 10, row: Row::level(self.row.id, min, max, 0.1, min).unit("decibels"), ..self }
    }

    pub fn display(&self, n: i32) -> Option<Value> {
        match self.row.kind {
            RowKind::Switch if matches!(n, 0 | 1) => Some(Value::Switch(n == 1)),
            RowKind::Choice if (n as usize) < self.row.options.len() => Some(Value::Choice(n as u32)),
            RowKind::Level => {
                let v = f64::from(n) / f64::from(self.scale);
                (self.row.min?..=self.row.max?).contains(&v).then_some(Value::Level(v))
            }
            _ => None,
        }
    }

    pub fn parse(&self, value: &Value) -> Option<i32> {
        let n = match (self.row.kind, value) {
            (RowKind::Switch, Value::Switch(v)) => i32::from(*v),
            (RowKind::Choice, Value::Choice(v)) => i32::try_from(*v).ok()?,
            (RowKind::Level, Value::Level(v)) if v.is_finite() => (v * f64::from(self.scale)).round() as i32,
            _ => return None,
        };
        self.display(n).filter(|_| self.writable).map(|_| n)
    }
}
