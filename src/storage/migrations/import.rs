//! Stream the old JSON map into the migration transaction. No second in-memory
//! receipt store, and duplicate keys fail the primary-key constraint.
use rusqlite::{Transaction, params};
use rusqlite_migration::{HookError, HookResult};
use serde::{
    Deserialize,
    de::{self, DeserializeSeed, MapAccess, Visitor},
};
use std::{fmt, fs::File, io::BufReader, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    digest: String,
    outcome: String,
}

struct Entries<'a>(&'a Transaction<'a>);

impl<'de> DeserializeSeed<'de> for Entries<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Entries<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("receipt entries")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut insert = self
            .0
            .prepare("INSERT INTO send_receipts VALUES(?,?,?)")
            .map_err(|_| de::Error::custom("cannot prepare receipt import"))?;
        while let Some((key, receipt)) = map.next_entry::<String, Receipt>()? {
            insert
                .execute(params![key, receipt.digest, receipt.outcome])
                .map_err(|_| de::Error::custom("invalid receipt"))?;
        }
        Ok(())
    }
}

struct Legacy<'a> {
    owner: &'a str,
    tx: &'a Transaction<'a>,
}

impl<'de> Visitor<'de> for Legacy<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("account-bound receipt file")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let (mut owner, mut entries) = (false, false);
        while let Some(field) = map.next_key::<String>()? {
            match field.as_str() {
                "owner" if !owner => {
                    if map.next_value::<String>()? != self.owner {
                        return Err(de::Error::custom("wrong receipt account"));
                    }
                    owner = true;
                }
                "entries" if !entries => {
                    map.next_value_seed(Entries(self.tx))?;
                    entries = true;
                }
                _ => return Err(de::Error::custom("unexpected receipt field")),
            }
        }
        if !owner || !entries {
            return Err(de::Error::custom("incomplete receipt file"));
        }
        Ok(())
    }
}

pub(super) fn receipts(tx: &Transaction, path: &Path, owner: &str) -> HookResult {
    use serde::Deserializer;
    let invalid = |_| HookError::Hook("cannot read legacy send receipts".into());
    if !super::super::present(path).map_err(invalid)? {
        return Ok(());
    }
    let file = File::open(path).map_err(invalid)?;
    // The old writer allowed up to one million records, 512 bytes each.
    if file.metadata().map_err(invalid)?.len() > 512_001_024 {
        return Err(HookError::Hook("invalid legacy receipt file".into()));
    }
    let mut json = serde_json::Deserializer::from_reader(BufReader::new(file));
    json.deserialize_map(Legacy { tx, owner })
        .and_then(|_| json.end())
        .map_err(|_| HookError::Hook("invalid legacy receipt file".into()))
}
