# iOS Integration Guide

Two ways to use Qail from iOS/macOS: the **Native Swift SDK** or **OpenAPI codegen**.

---

## Option 1: Native Swift SDK

### Install (Swift Package Manager)

```
File → Add Package Dependencies → https://github.com/qail-io/qail → sdk/swift
```

Or in `Package.swift`:

```swift
.package(path: "../qail.rs/sdk/swift"),
// then add "Qail" to your target dependencies
```

### Setup

```swift
import Qail

let qail = QailClient(config: .init(
    url: "https://engine.example.com",
    token: .string("your-jwt")
))

// Or with async token refresh
let qail = QailClient(config: .init(
    url: "https://engine.example.com",
    token: .provider { await getTokenFromKeychain() }
))
```

### Queries

```swift
// Define a Codable model
struct User: Decodable {
    let id: Int
    let name: String
    let email: String
    let active: Bool
}

// SELECT with filters
let users: [User] = try await qail.from("users")
    .select(["id", "name", "email"])
    .where("active", .eq, "true")
    .desc("created_at")
    .limit(10)
    .all()

// GET by ID
let user: User = try await qail.from("users").get(id: 42)

// INSERT
let res: MutationResponse<User> = try await qail.into("users")
    .values(["name": "Alice", "email": "alice@example.com"])
    .returning("*")
    .exec()

// UPDATE
let updated: MutationResponse<User> = try await qail.update("users")
    .set(["name": "Alice Updated"])
    .returning("*")
    .exec(id: 42)

// DELETE
let deleted = try await qail.delete("users").exec(id: 42)

// Raw DSL
let result: QueryResponse<User> = try await qail.query(
    "get users fields id, name where active = true limit 5"
)

// FK expansion (LEFT JOIN)
let orders: [Order] = try await qail.from("orders")
    .expand("users")
    .expand("products")
    .limit(20)
    .all()
```

### Error Handling

```swift
do {
    let _ = try await qail.into("users")
        .values(["email": "duplicate@test.com"])
        .exec()
} catch let error as QailError {
    print(error.code)      // "CONFLICT"
    print(error.message)   // "A record with this value already exists."
    print(error.hint)      // "Use a different value or update the existing record"
