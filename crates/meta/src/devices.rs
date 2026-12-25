use std::time::Duration;

use anyhow::anyhow;
use rusqlite::{Connection, OptionalExtension, Row, params};
use rustbox_api::{Device, key, valid_client_name};
use sha2::{Digest, Sha256};

use crate::{Error, Result, Store, from_ms, random_text, to_ms};

/// Limits how often a device's last connection is saved.
const SEEN_EVERY_MS: i64 = 60 * 1000;
/// What `valid_client_name` allows.
const MAX_NAME: usize = 40;

/// Keys and invitations are only stored like this.
fn hash_secret(s: &str) -> [u8; 32] {
    Sha256::digest(s).into()
}

fn device(r: &Row) -> rusqlite::Result<Device> {
    Ok(Device { id: r.get(0)?, name: r.get(1)?, created_at: from_ms(r.get(2)?), last_seen: from_ms(r.get(3)?), connected: false })
}

/// Reinstalling a device registers it again: it gets a number instead of failing.
fn unique_name(tx: &Connection, name: &str) -> Result<String> {
    let mut unique = name.to_owned();
    for n in 2.. {
        if !tx.query_row("SELECT EXISTS (SELECT 1 FROM devices WHERE name_key=?)", [key(&unique)], |r| r.get(0))? {
            break;
        }
        let suffix = format!(" {n}");
        let short: String = name.chars().take(MAX_NAME.saturating_sub(suffix.len())).collect();
        unique = format!("{}{suffix}", short.trim_end_matches([' ', '.']));
    }
    Ok(unique)
}

impl Store {
    /// Stores a single-use invitation and discards expired ones.
    pub fn add_invite(&self, secret: &str, ttl: Duration) -> Result<()> {
        let now = self.now();
        let expires = now.saturating_add(i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX));
        self.tx(|tx| {
            tx.execute("DELETE FROM invites WHERE expires_at < ?", [now])?;
            tx.execute("INSERT INTO invites VALUES (?,?)", params![hash_secret(secret), expires])?;
            Ok(())
        })
    }

    /// Trades an invitation for a new device's key.
    pub fn redeem(&self, secret: &str, name: &str) -> Result<(Device, String)> {
        self.tx(|tx| {
            if tx.execute("DELETE FROM invites WHERE secret_hash=? AND expires_at >= ?", params![hash_secret(secret), self.now()])? == 0 {
                return Err(Error::BadInvite);
            }
            self.insert_device(tx, name)
        })
    }

    /// Registers a device without an invitation: only for the server itself.
    pub fn add_device(&self, name: &str) -> Result<(Device, String)> {
        self.tx(|tx| self.insert_device(tx, name))
    }

    fn insert_device(&self, tx: &Connection, name: &str) -> Result<(Device, String)> {
        if !valid_client_name(name) {
            return Err(anyhow!("invalid device name: {name:?}").into());
        }
        let name = unique_name(tx, name)?;
        let token = random_text() + &random_text();
        let now = self.now();
        tx.execute(
            "INSERT INTO devices (name, name_key, token_hash, created_at, last_seen) VALUES (?,?,?,?,?)",
            params![name, key(&name), hash_secret(&token), now, now],
        )?;
        let at = from_ms(now);
        Ok((Device { id: tx.last_insert_rowid(), name, created_at: at, last_seen: at, connected: false }, token))
    }

    /// The device that owns a key.
    pub fn authenticate(&self, token: &str) -> Result<Device> {
        let db = self.db();
        let sql = "SELECT id, name, created_at, last_seen FROM devices WHERE token_hash=?";
        let d = db.prepare_cached(sql)?.query_row([hash_secret(token)], device).optional()?.ok_or(Error::NotFound)?;
        let now = self.now();
        if now.saturating_sub(to_ms(d.last_seen)) > SEEN_EVERY_MS {
            db.execute("UPDATE devices SET last_seen=? WHERE id=?", [now, d.id])?;
        }
        Ok(d)
    }

    /// The linked devices, by name.
    pub fn devices(&self) -> Result<Vec<Device>> {
        let db = self.db();
        let mut query = db.prepare_cached("SELECT id, name, created_at, last_seen FROM devices ORDER BY name_key")?;
        Ok(query.query_map([], device)?.collect::<rusqlite::Result<_>>()?)
    }

    /// Revokes a device's key. Its files are left alone.
    pub fn remove_device(&self, id: i64) -> Result<()> {
        match self.db().execute("DELETE FROM devices WHERE id=?", [id])? {
            0 => Err(Error::NotFound),
            _ => Ok(()),
        }
    }
}
