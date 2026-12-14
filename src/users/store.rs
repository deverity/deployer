//! Usuarios e sessoes no banco (a sessao guarda so o SHA-256 do token).

use crate::infra::db::Db;
use crate::infra::{Id, now};
use crate::users::{Role, User, UserInput};
use anyhow::{Result, anyhow};
use rusqlite::{OptionalExtension, params};

const USER_COLS: &str = "id, username, name, role, active, created_at";

const USER_COLS_ALIAS: &str = "u.id, u.username, u.name, u.role, u.active, u.created_at";

impl Db {
    // ---------- usuarios ----------
    pub fn count_users(&self) -> Result<usize> {
        let conn = self.lock()?;
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
        Ok(total as usize)
    }

    pub fn list_users(&self) -> Result<Vec<User>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {USER_COLS} FROM users ORDER BY id");
        query_users(&conn, &sql, [])
    }

    pub fn get_user(&self, id: Id) -> Result<Option<User>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {USER_COLS} FROM users WHERE id = ?1");
        user_by_id(&conn, id, &sql)
    }

    /// Para o login: usuario (ativo ou nao) e o hash da senha.
    pub fn get_user_for_login(&self, username: &str) -> Result<Option<(User, String)>> {
        let conn = self.lock()?;
        let sql = format!("SELECT {USER_COLS}, password_hash FROM users WHERE username = ?1");
        let mut stmt = conn.prepare(&sql)?;
        let row = stmt
            .query_row([username], |row| {
                Ok((UserColumns::read(row)?, row.get::<_, String>(6)?))
            })
            .optional()?;
        Ok(row.map(|(cols, hash)| (cols.into_user(), hash)))
    }

    /// `input.password` e ignorado aqui: a API ja manda o hash.
    pub fn create_user(&self, input: &UserInput, password_hash: &str) -> Result<User> {
        let ts = now();
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO users (username, name, role, active, password_hash, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                input.username,
                input.name,
                input.role.as_str(),
                input.active,
                password_hash,
                ts
            ],
        )
        .map_err(|err| username_error(err, &input.username))?;
        Ok(User {
            id: conn.last_insert_rowid(),
            username: input.username.clone(),
            name: input.name.clone(),
            role: input.role,
            active: input.active,
            created_at: ts,
        })
    }

    /// Revoga sessoes na troca de senha e na desativacao; so a troca pode preservar `keep_session`.
    pub fn update_user(
        &self,
        id: Id,
        input: &UserInput,
        password_hash: Option<&str>,
        keep_session: Option<&str>,
    ) -> Result<Option<User>> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let sql = format!("SELECT {USER_COLS} FROM users WHERE id = ?1");
        if user_by_id(&tx, id, &sql)?.is_none() {
            return Ok(None);
        }
        tx.execute(
            "UPDATE users SET username = ?1, name = ?2, role = ?3, active = ?4 WHERE id = ?5",
            params![
                input.username,
                input.name,
                input.role.as_str(),
                input.active,
                id
            ],
        )
        .map_err(|err| username_error(err, &input.username))?;
        if let Some(hash) = password_hash {
            tx.execute(
                "UPDATE users SET password_hash = ?1 WHERE id = ?2",
                params![hash, id],
            )?;
        }
        if !input.active {
            delete_sessions(&tx, id, None)?;
        } else if password_hash.is_some() {
            delete_sessions(&tx, id, keep_session)?;
        }
        let user = user_by_id(&tx, id, &sql)?;
        tx.commit()?;
        Ok(user)
    }

    /// Apaga o usuario, as sessoes e as participacoes em projetos.
    pub fn delete_user(&self, id: Id) -> Result<bool> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM pipeline_permissions WHERE user_id = ?1", [id])?;
        tx.execute("DELETE FROM project_members WHERE user_id = ?1", [id])?;
        let deleted = tx.execute("DELETE FROM users WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(deleted > 0)
    }

    pub fn set_password(
        &self,
        user_id: Id,
        password_hash: &str,
        keep_session: Option<&str>,
    ) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        tx.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user_id],
        )?;
        delete_sessions(&tx, user_id, keep_session)?;
        tx.commit()?;
        Ok(())
    }

    // ---------- sessoes ----------
    pub fn create_session(&self, user_id: Id, token_hash: &str, expires_at: &str) -> Result<()> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let created_at = now();
        tx.execute("DELETE FROM sessions WHERE expires_at <= ?1", [&created_at])?;
        tx.execute(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![token_hash, user_id, created_at, expires_at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Usuario dono da sessao, se ela existe, nao expirou e o usuario esta ativo.
    pub fn session_user(&self, token_hash: &str) -> Result<Option<User>> {
        let conn = self.lock()?;
        let sql = format!(
            "SELECT {USER_COLS_ALIAS} FROM users u
               JOIN sessions s ON s.user_id = u.id
              WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.active <> 0"
        );
        let mut stmt = conn.prepare(&sql)?;
        let row = stmt
            .query_row(params![token_hash, now()], UserColumns::read)
            .optional()?;
        Ok(row.map(UserColumns::into_user))
    }

    pub fn delete_session(&self, token_hash: &str) -> Result<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])?;
        Ok(())
    }

    /// Apaga as sessoes de um usuario, menos `keep` (para "trocar senha" nao derrubar a sessao atual).
    #[cfg(test)]
    pub fn delete_user_sessions(&self, user_id: Id, keep: Option<&str>) -> Result<()> {
        let conn = self.lock()?;
        delete_sessions(&conn, user_id, keep)
    }
}

fn delete_sessions(conn: &rusqlite::Connection, user_id: Id, keep: Option<&str>) -> Result<()> {
    match keep {
        Some(keep) => {
            conn.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND token_hash <> ?2",
                params![user_id, keep],
            )?;
        }
        None => {
            conn.execute("DELETE FROM sessions WHERE user_id = ?1", [user_id])?;
        }
    }
    Ok(())
}

struct UserColumns {
    id: Id,
    username: String,
    name: String,
    role: String,
    active: i64,
    created_at: String,
}

impl UserColumns {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            username: row.get(1)?,
            name: row.get(2)?,
            role: row.get(3)?,
            active: row.get(4)?,
            created_at: row.get(5)?,
        })
    }

    fn into_user(self) -> User {
        User {
            id: self.id,
            username: self.username,
            name: self.name,
            role: Role::parse(&self.role).unwrap_or_default(),
            active: self.active != 0,
            created_at: self.created_at,
        }
    }
}

fn query_users(
    conn: &rusqlite::Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<User>> {
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map(params, UserColumns::read)?;
    Ok(rows
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(UserColumns::into_user)
        .collect())
}

fn user_by_id(conn: &rusqlite::Connection, id: Id, sql: &str) -> Result<Option<User>> {
    let mut stmt = conn.prepare(sql)?;
    let row = stmt.query_row([id], UserColumns::read).optional()?;
    Ok(row.map(UserColumns::into_user))
}

/// Mensagem de erro do INSERT/UPDATE de usuario: UNIQUE vira "ja existe".
fn username_error(err: rusqlite::Error, username: &str) -> anyhow::Error {
    let duplicate = match &err {
        rusqlite::Error::SqliteFailure(e, _) => e.code == rusqlite::ErrorCode::ConstraintViolation,
        _ => false,
    };
    if duplicate {
        anyhow!("o usuario '{username}' ja existe")
    } else {
        anyhow::Error::new(err).context("gravando usuario")
    }
}

#[cfg(test)]
mod tests {

    use crate::infra::db::test_support::*;
    #[test]
    fn usuario_crud_login_senha_e_desativacao() {
        let db = test_db();
        assert_eq!(db.count_users().unwrap(), 0);

        let alice = db
            .create_user(&user_input("alice", "Alice"), "hash-1")
            .unwrap();
        assert_eq!(alice.username, "alice");
        assert_eq!(alice.role, Role::Member);
        assert!(alice.active);
        assert_eq!(db.count_users().unwrap(), 1);
        assert_eq!(db.get_user(alice.id).unwrap().unwrap(), alice);
        assert!(db.get_user(99_999).unwrap().is_none());

        let bob = db.create_user(&user_input("bob", "Bob"), "hash-b").unwrap();
        assert_eq!(db.list_users().unwrap(), vec![alice.clone(), bob.clone()]);

        // Username duplicado -> erro com "ja existe".
        let err = db
            .create_user(&user_input("alice", "Outra Alice"), "x")
            .unwrap_err();
        assert!(err.to_string().contains("ja existe"), "mensagem: {err}");

        // Login devolve o usuario e o hash.
        let (login, hash) = db.get_user_for_login("alice").unwrap().unwrap();
        assert_eq!(login, alice);
        assert_eq!(hash, "hash-1");
        assert!(db.get_user_for_login("ninguem").unwrap().is_none());

        // Update sem senha mantem o hash; com senha troca.
        let mut upd = user_input("alice", "Alice Maria");
        upd.role = Role::Admin;
        let sem_senha = db.update_user(alice.id, &upd, None, None).unwrap().unwrap();
        assert_eq!(sem_senha.name, "Alice Maria");
        assert_eq!(sem_senha.role, Role::Admin);
        assert_eq!(db.get_user_for_login("alice").unwrap().unwrap().1, "hash-1");
        assert!(db.update_user(99_999, &upd, None, None).unwrap().is_none());

        let com_senha = db
            .update_user(alice.id, &upd, Some("hash-2"), None)
            .unwrap()
            .unwrap();
        assert_eq!(com_senha.role, Role::Admin);
        assert_eq!(db.get_user_for_login("alice").unwrap().unwrap().1, "hash-2");

        // set_password troca so o hash.
        db.set_password(alice.id, "hash-3", None).unwrap();
        assert_eq!(db.get_user_for_login("alice").unwrap().unwrap().1, "hash-3");

        // Desativar apaga as sessoes.
        db.create_session(alice.id, "sessao-a", &in_days(1))
            .unwrap();
        db.create_session(alice.id, "sessao-b", &in_days(1))
            .unwrap();
        assert!(db.session_user("sessao-a").unwrap().is_some());
        let mut off = user_input("alice", "Alice Maria");
        off.role = Role::Admin;
        off.active = false;
        let inativa = db.update_user(alice.id, &off, None, None).unwrap().unwrap();
        assert!(!inativa.active);
        assert!(db.session_user("sessao-a").unwrap().is_none());
        assert!(db.session_user("sessao-b").unwrap().is_none());

        // Delete apaga sessoes e participacoes em projetos.
        db.create_session(alice.id, "sessao-c", &in_days(1))
            .unwrap();
        let proj = db
            .create_project(&project_input("P", vec![alice.id, bob.id]))
            .unwrap();
        assert_eq!(proj.members, vec![alice.id, bob.id]);
        assert!(db.delete_user(alice.id).unwrap());
        assert!(db.get_user(alice.id).unwrap().is_none());
        assert!(db.get_user_for_login("alice").unwrap().is_none());
        assert!(db.session_user("sessao-c").unwrap().is_none());
        assert_eq!(
            db.get_project(proj.id).unwrap().unwrap().members,
            vec![bob.id]
        );
        assert!(!db.delete_user(alice.id).unwrap());
    }

    #[test]
    fn sessao_valida_expirada_inativa_e_deletes() {
        let db = test_db();
        let alice = db.create_user(&user_input("alice", "Alice"), "h").unwrap();
        let bob = db.create_user(&user_input("bob", "Bob"), "h2").unwrap();

        db.create_session(alice.id, "valida", &in_days(30)).unwrap();
        db.create_session(alice.id, "expirada", &in_days(-1))
            .unwrap();
        db.create_session(alice.id, "fica", &in_days(30)).unwrap();
        db.create_session(alice.id, "sai", &in_days(30)).unwrap();
        db.create_session(bob.id, "do-bob", &in_days(30)).unwrap();

        assert_eq!(db.session_user("valida").unwrap().unwrap().id, alice.id);
        assert!(db.session_user("expirada").unwrap().is_none());
        assert!(db.session_user("nao-existe").unwrap().is_none());

        db.delete_session("valida").unwrap();
        assert!(db.session_user("valida").unwrap().is_none());
        db.delete_session("nao-existe").unwrap();

        // delete_user_sessions com keep mantem so a indicada.
        db.delete_user_sessions(alice.id, Some("fica")).unwrap();
        assert_eq!(db.session_user("fica").unwrap().unwrap().id, alice.id);
        assert!(db.session_user("sai").unwrap().is_none());
        assert!(db.session_user("expirada").unwrap().is_none());
        assert!(
            db.session_user("do-bob").unwrap().is_some(),
            "sessao de outro usuario nao e tocada"
        );

        // Usuario inativo perde a sessao (session_user devolve None).
        let mut off = user_input("bob", "Bob");
        off.active = false;
        db.update_user(bob.id, &off, None, None).unwrap().unwrap();
        assert!(db.session_user("do-bob").unwrap().is_none());

        // keep None apaga todas.
        db.delete_user_sessions(alice.id, None).unwrap();
        assert!(db.session_user("fica").unwrap().is_none());
    }
}
