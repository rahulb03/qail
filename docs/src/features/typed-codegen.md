# Typed Codegen

QAIL can generate fully typed Rust modules from your `schema.qail` file, enabling compile-time checked table and column references.

## Setup

### 1. Add build script

Create or update your `build.rs`:

```rust
fn main() {
    let out_dir = std::env::var("OUT_DIR").unwrap();
    qail_core::build::generate_typed_schema(
        "schema.qail",
        &format!("{}/schema.rs", out_dir)
    ).unwrap();
    
    println!("cargo:rerun-if-changed=schema.qail");
}
```

### 2. Include generated module

In your `lib.rs` or `main.rs`:

```rust
include!(concat!(env!("OUT_DIR"), "/schema.rs"));
```

## Usage

### Generated Structure

From this schema:
```qail
table users {
    id UUID primary_key
    email TEXT not_null
    age INT
}

table posts {
    id UUID primary_key
    user_id UUID ref:users.id
    title TEXT
}
```

QAIL generates:
```rust
pub mod users {
    pub struct Users;
    impl Table for Users { ... }
    
    pub const table: Users = Users;
    pub const id: TypedColumn<uuid::Uuid> = ...;
    pub const email: TypedColumn<String> = ...;
    pub const age: TypedColumn<i32> = ...;
}

pub mod posts {
    pub struct Posts;
    pub const table: Posts = Posts;
    pub const user_id: TypedColumn<uuid::Uuid> = ...;
}
```

### Using Typed References

```rust
use schema::{users, posts};

// Tables and columns are type-safe
Qail::get(users::table)
    .columns([users::id, users::email])
    .join_on(posts::table)?
```

## Type Mapping

| QAIL Type | Rust Type |
|-----------|-----------|
| `UUID` | `uuid::Uuid` |
| `TEXT`, `VARCHAR` | `String` |
| `INT`, `INTEGER` | `i32` |
| `BIGINT` | `i64` |
| `FLOAT`, `REAL` | `f32` |
| `DOUBLE` | `f64` |
| `BOOL` | `bool` |
| `TIMESTAMP` | `chrono::DateTime<Utc>` |
| `JSON`, `JSONB` | `serde_json::Value` |

## Logic-Safe Relations (Scenario B)

QAIL codegen now generates **compile-time relationship checking** using the `RelatedTo<T>` trait.

### How It Works

When schema.qail contains foreign key references:
```qail
table posts {
    user_id UUID ref:users.id
}
```

The codegen produces:
