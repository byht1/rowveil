//! MCP server (`rowveil mcp`): gives AI tools access to the saved connections over stdin / stdout.
//!
//! - The client never receives a connection URL, so it never sees a password.
//! - A connection is read-only for MCP when its "read-only" or "MCP read-only" setting is on
//!   (the second one is on by default). See [`Db::run_read_only`] for how that is enforced.
//! - The connection list is read again for each call: changes made in the app apply at once.
//! - `add_connection` saves a new connection (its URL encrypted, see [`crate::secrets`]). It is
//!   always read-only for AI tools: only the user can allow writes, in the app.

use crate::config::{self, ConnConfig};
use crate::db::{self, Db, Dialect, CONSOLE_ROW_LIMIT};
use crate::schema::{self, DbSchema, Table};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

/// Protocol versions with the same stdio framing and tool calls, the latest first.
const PROTOCOLS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_ROWS: usize = 100;

const INSTRUCTIONS: &str = "Rowveil gives access to the user's saved database connections. \
Call list_connections first, then get_schema, then run_sql (or redis_command for Redis). \
add_connection saves a new connection for the user; it is read-only for AI tools until the user changes that in Rowveil. \
A connection with readOnly = true accepts only statements that read data, one per call. \
On other connections run_sql can change data: be careful, above all with a PROD tag. \
BigQuery bills by scanned bytes, and LIMIT does not reduce them: select only the columns you need; \
\"EXPLAIN <query>\" reports the bytes without running the query.";

pub struct Mcp {
    url: Option<String>,
    data_dir: PathBuf,
    read_only: bool,
    /// Open databases by connection id and read-only mode, with the URL they were opened with.
    pools: Mutex<HashMap<(String, bool), (String, Db)>>,
    schemas: Mutex<HashMap<String, Arc<DbSchema>>>,
}

/// Runs the server until the client closes stdin.
pub async fn serve(url: Option<String>, data_dir: PathBuf, read_only: bool) -> Result<()> {
    let mcp = Arc::new(Mcp::new(url, data_dir, read_only));
    let out = Arc::new(Mutex::new(tokio::io::stdout()));
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut tasks = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        // A slow query must not block the next request.
        let (mcp, out) = (mcp.clone(), out.clone());
        tasks.spawn(async move {
            if let Some(reply) = mcp.handle(&line).await {
                let mut out = out.lock().await;
                let _ = out.write_all(format!("{reply}\n").as_bytes()).await;
                let _ = out.flush().await;
            }
        });
        while tasks.try_join_next().is_some() {}
    }
    while tasks.join_next().await.is_some() {}
    Ok(())
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

impl Mcp {
    pub fn new(url: Option<String>, data_dir: PathBuf, read_only: bool) -> Self {
        Self { url, data_dir, read_only, pools: Mutex::default(), schemas: Mutex::default() }
    }

    /// Answers one JSON-RPC message. Notifications get no answer.
    pub async fn handle(&self, line: &str) -> Option<Value> {
        let msg: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => return Some(rpc_error(Value::Null, -32700, "Parse error")),
        };
        let Some(method) = msg["method"].as_str() else {
            return Some(rpc_error(msg.get("id").cloned().unwrap_or_default(), -32600, "Invalid request"));
        };
        let id = msg.get("id")?.clone();
        let params = &msg["params"];
        let result = match method {
            "initialize" => {
                let asked = params["protocolVersion"].as_str().unwrap_or("");
                let version = PROTOCOLS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOLS[0]);
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "rowveil", "title": "Rowveil", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tools() }),
            "tools/call" => {
                let name = params["name"].as_str().unwrap_or("");
                let empty = Map::new();
                let args = params["arguments"].as_object().unwrap_or(&empty);
                let (text, is_error) = match self.call(name, args).await {
                    Ok(v) => (v.to_string(), false),
                    Err(e) => (format!("{e:#}"), true),
                };
                json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
            }
            _ => return Some(rpc_error(id, -32601, "Method not found")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    async fn call(&self, tool: &str, args: &Map<String, Value>) -> Result<Value> {
        if tool == "list_connections" {
            let list: Vec<Value> = self
                .connections()
                .iter()
                .map(|c| {
                    let dialect = db::normalize_url(&c.url).ok().map(|x| x.0);
                    json!({ "id": c.id, "name": c.name, "dialect": dialect, "tags": c.tags, "readOnly": self.is_read_only(c) })
                })
                .collect();
            return Ok(json!({ "connections": list }));
        }
        if tool == "add_connection" {
            let url = text(args, "url")?.trim().to_string();
            return self.add_connection(&url, args).await.map_err(|e| anyhow!(redact(&format!("{e:#}"), &url)));
        }
        let conn = self.find(text(args, "connection")?)?;
        let res = match tool {
            "get_schema" => self.get_schema(&conn, args).await,
            "run_sql" => self.run_sql(&conn, args).await,
            "redis_command" => self.redis_command(&conn, args).await,
            _ => Err(anyhow!("Unknown tool: {tool}")),
        };
        // Driver errors can quote parts of the URL.
        res.map_err(|e| anyhow!(redact(&format!("{e:#}"), &conn.url)))
    }

    /// Checks that the URL connects, then saves the connection, read-only for AI tools.
    async fn add_connection(&self, url: &str, args: &Map<String, Value>) -> Result<Value> {
        let db = db::connect(url).await.context("Cannot connect; the connection was not saved")?;
        let dialect = db.dialect();
        db.close().await;
        let name = match args.get("name").and_then(Value::as_str).map(str::trim) {
            Some(n) if !n.is_empty() => n.to_string(),
            _ => config::name_from_url(url),
        };
        let tags: Vec<String> = args
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
            .unwrap_or_default();
        let conn = ConnConfig {
            id: uuid::Uuid::new_v4().to_string(),
            name,
            url: url.to_string(),
            read_only: args.get("readOnly").and_then(Value::as_bool).unwrap_or(false),
            mcp_read_only: true,
            tags: config::normalize_tags(&tags),
            source: "user".into(),
            scan_limit: None,
        };
        config::append_user_connection(&config::store_path(&self.data_dir), conn.clone())?;
        Ok(json!({
            "id": conn.id,
            "name": conn.name,
            "dialect": dialect,
            "tags": conn.tags,
            "readOnly": true,
            "note": "Saved in Rowveil. AI tools can only read it; the user can allow changes in the connection settings.",
        }))
    }

    fn connections(&self) -> Vec<ConnConfig> {
        let mut all = config::env_connections(self.url.as_deref());
        all.extend(config::load_user_connections(&config::store_path(&self.data_dir)));
        all
    }

    fn is_read_only(&self, c: &ConnConfig) -> bool {
        self.read_only || c.read_only || c.mcp_read_only
    }

    /// A connection by id or by name.
    fn find(&self, key: &str) -> Result<ConnConfig> {
        let all = self.connections();
        if let Some(c) = all.iter().find(|c| c.id == key) {
            return Ok(c.clone());
        }
        let mut named = all.into_iter().filter(|c| c.name.eq_ignore_ascii_case(key));
        match (named.next(), named.next()) {
            (Some(c), None) => Ok(c),
            (Some(_), Some(_)) => bail!("Several connections have the name \"{key}\": use the id from list_connections"),
            _ => bail!("Connection \"{key}\" not found: call list_connections"),
        }
    }

    async fn db(&self, c: &ConnConfig) -> Result<Db> {
        let read_only = self.is_read_only(c);
        let key = (c.id.clone(), read_only);
        if let Some((url, db)) = self.pools.lock().await.get(&key) {
            if *url == c.url {
                return Ok(db.clone());
            }
        }
        // Connect without the lock: a slow server must not block the other connections.
        let db = if read_only { db::connect_read_only(&c.url).await? } else { db::connect(&c.url).await? };
        self.pools.lock().await.insert(key, (c.url.clone(), db.clone()));
        Ok(db)
    }

    async fn schema(&self, c: &ConnConfig, db: &Db, refresh: bool) -> Result<Arc<DbSchema>> {
        if !refresh {
            if let Some(s) = self.schemas.lock().await.get(&c.id) {
                return Ok(s.clone());
            }
        }
        let s = Arc::new(schema::introspect(db).await?);
        self.schemas.lock().await.insert(c.id.clone(), s.clone());
        Ok(s)
    }

    async fn get_schema(&self, c: &ConnConfig, args: &Map<String, Value>) -> Result<Value> {
        let db = self.db(c).await?;
        if let Db::Redis(r) = &db {
            return r.overview().await;
        }
        let only_schema = args.get("schema").and_then(Value::as_str);
        let table = args.get("table").and_then(Value::as_str);
        let refresh = args.get("refresh").and_then(Value::as_bool).unwrap_or(false);
        let pick = |s: &DbSchema| -> Vec<Table> {
            s.tables.iter().filter(|t| only_schema.is_none_or(|x| x == t.schema) && table.is_none_or(|x| x == t.name)).cloned().collect()
        };
        let mut s = self.schema(c, &db, refresh).await?;
        let mut tables = pick(&s);
        if tables.is_empty() && !refresh {
            // The table may be new.
            s = self.schema(c, &db, true).await?;
            tables = pick(&s);
        }
        let Some(name) = table else {
            let list: Vec<Value> = tables.iter().map(|t| json!({ "schema": t.schema, "name": t.name, "kind": t.kind, "rowEstimate": t.row_estimate })).collect();
            return Ok(json!({ "dialect": s.dialect, "schemas": s.schemas, "defaultSchema": s.default_schema, "tables": list }));
        };
        if tables.is_empty() {
            bail!("Table \"{name}\" not found");
        }
        Ok(json!({ "dialect": s.dialect, "tables": tables }))
    }

    async fn run_sql(&self, c: &ConnConfig, args: &Map<String, Value>) -> Result<Value> {
        let sql = text(args, "sql")?;
        let limit = args.get("limit").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(DEFAULT_ROWS).clamp(1, CONSOLE_ROW_LIMIT);
        let db = self.db(c).await?;
        if db.dialect() == Dialect::Redis {
            bail!("This is a Redis connection: use redis_command");
        }
        let started = Instant::now();
        let mut results = if self.is_read_only(c) {
            db.run_read_only(sql).await.context("This connection is read-only for AI tools")?
        } else {
            let res = db.run_console(sql).await;
            // The statement may have changed the tables (also when a later statement failed).
            self.schemas.lock().await.remove(&c.id);
            res?
        };
        for r in &mut results {
            if r.rows.len() > limit {
                r.rows.truncate(limit);
                r.truncated = true;
            }
        }
        Ok(json!({ "results": results, "durationMs": started.elapsed().as_millis() as u64 }))
    }

    async fn redis_command(&self, c: &ConnConfig, args: &Map<String, Value>) -> Result<Value> {
        let command = text(args, "command")?;
        let n = args.get("db").and_then(Value::as_i64).unwrap_or(0);
        let Db::Redis(r) = self.db(c).await? else { bail!("This is not a Redis connection: use run_sql") };
        // CONFIG GET requirepass returns the server password.
        let words = crate::kv::split_command(command)?;
        let name = words.first().map(|w| String::from_utf8_lossy(w).to_ascii_uppercase()).unwrap_or_default();
        if matches!(name.as_str(), "CONFIG" | "ACL") {
            bail!("{name} is not available to AI tools: it can show passwords");
        }
        let reply = r.command(n, command, self.is_read_only(c)).await?;
        Ok(json!({ "reply": reply }))
    }
}

fn text<'a>(args: &'a Map<String, Value>, name: &str) -> Result<&'a str> {
    args.get(name).and_then(Value::as_str).filter(|s| !s.trim().is_empty()).ok_or_else(|| anyhow!("Missing argument \"{name}\""))
}

/// Removes the connection URL and its password from a message.
fn redact(msg: &str, url: &str) -> String {
    let mut out = msg.replace(url, "[connection URL]");
    let authority = url.split_once("://").map(|x| x.1).unwrap_or("");
    let Some((creds, _)) = authority.rsplit_once('@') else { return out };
    let Some((user, password)) = creds.split_once(':') else { return out };
    for p in [password.to_string(), db::percent_decode(password)] {
        // A password equal to the user name is no secret, and hiding it makes errors unreadable.
        if !p.is_empty() && p != user {
            out = out.replace(&p, "****");
        }
    }
    out
}

fn tools() -> Value {
    let connection = json!({ "type": "string", "description": "Connection id or name from list_connections" });
    json!([
        {
            "name": "list_connections",
            "description": "List the saved database connections: id, name, dialect, tags (for example PROD) and readOnly. Passwords and URLs are never returned.",
            "inputSchema": { "type": "object", "properties": {} },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": "add_connection",
            "description": "Save a new connection in Rowveil from a connection URL (postgres://, mysql://, sqlite://, redis://, bigquery://). The URL is tested first, then stored encrypted; it is never returned. The new connection is read-only for AI tools until the user changes that in Rowveil.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "Connection URL, for example postgres://user:password@host:5432/db. Encode special characters of the password (@ as %40)." },
                    "name": { "type": "string", "description": "Display name (default: taken from the URL)" },
                    "tags": { "type": "array", "items": { "type": "string" }, "description": "Labels such as DEV, PROD, LOCAL" },
                    "readOnly": { "type": "boolean", "description": "Read-only also for the user in the app (default false)" },
                },
                "required": ["url"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false, "openWorldHint": true },
        },
        {
            "name": "get_schema",
            "description": "Without \"table\": list the tables and views of a connection. With \"table\": its columns, primary key, foreign keys and indexes. For Redis: a server overview.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connection": connection,
                    "schema": { "type": "string", "description": "Only this schema (PostgreSQL), database (MySQL) or dataset (BigQuery)" },
                    "table": { "type": "string", "description": "Table or view name, without the schema" },
                    "refresh": { "type": "boolean", "description": "Read the schema again instead of using the cached one" },
                },
                "required": ["connection"],
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false },
        },
        {
            "name": "run_sql",
            "description": "Run SQL in the dialect of the connection (PostgreSQL, MySQL, SQLite, BigQuery). When the connection has readOnly = true, only one statement that reads data is allowed; otherwise any SQL runs, also statements that change or delete data.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connection": connection,
                    "sql": { "type": "string" },
                    "limit": { "type": "integer", "minimum": 1, "maximum": CONSOLE_ROW_LIMIT, "description": "Rows to return per result set (default 100). \"truncated\" tells that there are more." },
                },
                "required": ["connection", "sql"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false },
        },
        {
            "name": "redis_command",
            "description": "Run one Redis command, for example \"HGETALL user:1\". When the connection has readOnly = true, only commands that read are allowed. Use SCAN instead of KEYS on big databases.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connection": connection,
                    "command": { "type": "string" },
                    "db": { "type": "integer", "minimum": 0, "description": "Database number (default 0)" },
                },
                "required": ["connection", "command"],
            },
            "annotations": { "readOnlyHint": false, "destructiveHint": true, "openWorldHint": false },
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn call(m: &Mcp, tool: &str, args: Value) -> (String, bool) {
        let req = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
        let r = m.handle(&req.to_string()).await.unwrap();
        (r["result"]["content"][0]["text"].as_str().unwrap().to_string(), r["result"]["isError"].as_bool().unwrap())
    }

    #[test]
    fn redacts_passwords() {
        let url = "postgres://app:p%40ss@h/db";
        assert_eq!(redact(&format!("bad {url}: p@ss p%40ss"), url), "bad [connection URL]: **** ****");
        assert_eq!(redact("no user postgres", "postgres://postgres:postgres@h/db"), "no user postgres");
    }

    #[tokio::test]
    async fn protocol() {
        let m = Mcp::new(None, std::env::temp_dir().join("rowveil-mcp-none"), false);
        let r = m.handle(r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#).await.unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(m.handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).await.is_none());
        assert_eq!(m.handle("{").await.unwrap()["error"]["code"], -32700);
        assert_eq!(m.handle(r#"{"jsonrpc":"2.0","id":2,"method":"nope"}"#).await.unwrap()["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn sqlite_read_only_by_default() {
        let dir = std::env::temp_dir().join(format!("rowveil-mcp-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.db");
        std::fs::write(&file, b"").unwrap();
        let url = format!("sqlite://{}", file.display().to_string().replace('\\', "/"));
        let save = |flags: &[(&str, Value)]| {
            let mut c = json!({ "id": "c1", "name": "Test", "url": url });
            for (k, v) in flags {
                c[*k] = v.clone();
            }
            std::fs::write(dir.join("connections.json"), json!([c]).to_string()).unwrap();
        };
        let m = Mcp::new(None, dir.clone(), false);
        let sql = |s: &str| json!({ "connection": "test", "sql": s });

        // MCP read-only is off: any SQL.
        save(&[("mcpReadOnly", json!(false))]);
        let (t, err) = call(&m, "run_sql", sql("create table t (id integer primary key, a text); insert into t (a) values ('update'), ('b')")).await;
        assert!(!err, "{t}");

        // The connection's own read-only setting wins.
        save(&[("mcpReadOnly", json!(false)), ("readOnly", json!(true))]);
        assert!(call(&m, "run_sql", sql("delete from t")).await.1);

        // No setting in the file: read-only. The same process sees the change.
        save(&[]);
        let (t, err) = call(&m, "run_sql", json!({ "connection": "c1", "sql": "select a from t where a <> 'delete;'", "limit": 1 })).await;
        assert!(!err, "{t}");
        let v: Value = serde_json::from_str(&t).unwrap();
        assert_eq!(v["results"][0]["rows"], json!([["update"]]));
        assert_eq!(v["results"][0]["truncated"], true);
        let copy = format!("vacuum into '{}'", dir.join("copy.db").display());
        for bad in ["delete from t", "with x as (select 1) delete from t", "select 1; delete from t", "attach 'x.db' as x", copy.as_str()] {
            assert!(call(&m, "run_sql", sql(bad)).await.1, "{bad}");
        }
        let (t, _) = call(&m, "run_sql", sql("select count(*) from t")).await;
        assert!(t.contains("[[2]]") || t.contains("[[\"2\"]]"), "{t}");

        let (t, _) = call(&m, "list_connections", json!({})).await;
        assert!(t.contains("\"readOnly\":true") && !t.contains("sqlite://"), "{t}");

        // add_connection: tested, saved encrypted, read-only for MCP, URL not returned.
        let (t, err) = call(&m, "add_connection", json!({ "url": url, "name": "Added", "tags": ["dev"] })).await;
        assert!(!err && !t.contains("sqlite://") && t.contains("\"readOnly\":true"), "{t}");
        let saved = std::fs::read_to_string(dir.join("connections.json")).unwrap();
        assert!(!saved.contains("a.db"), "{saved}");
        let added = config::load_user_connections(&dir.join("connections.json"));
        assert_eq!((added.len(), added[1].name.as_str(), added[1].mcp_read_only), (2, "Added", true));
        assert_eq!(added[1].tags, ["DEV"]);
        assert!(call(&m, "run_sql", json!({ "connection": "Added", "sql": "delete from t" })).await.1);
        let (t, err) = call(&m, "add_connection", json!({ "url": "postgres://u:s3cret@127.0.0.1:1/db" })).await;
        assert!(err && !t.contains("s3cret"), "{t}");
        assert_eq!(config::load_user_connections(&dir.join("connections.json")).len(), 2);
        let (t, _) = call(&m, "get_schema", json!({ "connection": "c1", "table": "t" })).await;
        assert!(t.contains("\"primaryKey\":[\"id\"]"), "{t}");
        assert!(call(&m, "redis_command", json!({ "connection": "c1", "command": "GET a" })).await.1);
        for (_, db) in m.pools.lock().await.values() {
            db.close().await;
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
