# CLI Commands

The `qail` command-line tool — v3.1.0.

## Installation

```bash
cargo install qail
```

## Commands

### `qail init`

Initialize a new QAIL project. Auto-detects running PostgreSQL instances on the host, Docker, and Podman.

```bash
# Interactive mode — scans for running databases
qail init
# 🪝 QAIL Project Initialization
# Scanning for PostgreSQL instances...
#   ✓ Found 2 instance(s):
#     1.  🖥  host localhost:5432 (host)
#     2.  🐳 docker localhost:5433 (docker) — my-pg
#     3.  Enter URL manually
# Select [1-3]:

# Non-interactive mode (CI/scripting)
qail init --name myapp --mode postgres --url postgres://localhost/mydb
qail init --name myapp --mode hybrid --url postgres://localhost/mydb --deployment docker
```

**Options:**
- `--name <NAME>`: Project name
- `--mode <MODE>`: Database mode (`postgres`, `qdrant`, `hybrid`)
- `--url <URL>`: Database URL (skips interactive prompt)
- `--deployment <TYPE>`: Deployment type (`host`, `docker`, `podman`)

Generates `qail.toml` and necessary migration files.

---

### `qail exec`

Execute QAIL statements against a database:

```bash
# Inline queries
qail exec "get users'id'email[active = true]" --url postgres://...
qail exec "add users fields name, email values 'Alice', 'a@test.com'" --url postgres://... --tx
qail exec "set users[id = 1] fields name = 'Bob'" --url postgres://...

# Count rows
qail exec "cnt orders[status = 'paid']" --url postgres://...
# → SELECT COUNT(*) FROM orders WHERE status = 'paid'

# JSON output (pipe-friendly)
qail exec "get users" --url postgres://... --json
qail exec "get users" --url postgres://... --json | jq '.[].email'

# From file
qail exec -f seed.qail --url postgres://...

# Dry-run (preview generated SQL)
qail exec "get users'*'" --dry-run
# 📋 Parsed 1 QAIL statement(s)
# 🔍 DRY-RUN MODE — Generated SQL:
#   SELECT * FROM users

# With SSH tunnel
qail exec "get users" --url postgres://remote/db --ssh user@bastion
```

**Syntax:**

```
add <table> fields <col1>, <col2> values <val1>, <val2>
set <table>[id = $1] fields name = 'new', updated_at = now
del <table>[id = $1]
get <table>'id'name[active = true]
cnt <table>[active = true]
```

**Value Types:**

| Type | Examples |
|------|----------|
| Strings | `'hello'`, `"world"` |
| Numbers | `42`, `3.14`, `-1` |
| Booleans | `true`, `false` |
| Null | `null` |
| Parameters | `$1`, `$2`, `:name` |
| Intervals | `24h`, `7d`, `30m` |
| JSON | `["a", "b"]`, `{"key": "val"}` |
| Timestamp | `now` |

**Options:**
- `-f, --file <FILE>`: Path to `.qail` file with statements
- `-u, --url <URL>`: Database connection URL
- `--json`: Output SELECT results as JSON array
- `--tx`: Wrap all statements in a transaction
- `--dry-run`: Preview generated SQL without executing
- `--ssh <USER@HOST>`: SSH tunnel via bastion host

---

### `qail pull`

Extract schema from a live database:

```bash
qail pull postgres://user:pass@localhost/db > schema.qail
```

---

### `qail diff`

Compare two schemas or detect drift against a live database:

```bash
