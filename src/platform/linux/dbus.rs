//! Synchronous D-Bus calls for the platform layer. zbus runs a small runtime on each calling thread
//! (zbus::block_on), so every thread keeps its own session/system connection.

use std::cell::RefCell;
use zbus::Connection;
use zbus::zvariant::DynamicType;

thread_local! {
    static SESSION: RefCell<Option<Connection>> = const { RefCell::new(None) };
    static SYSTEM: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

fn cached(cell: &'static std::thread::LocalKey<RefCell<Option<Connection>>>, system: bool) -> zbus::Result<Connection> {
    cell.with(|c| {
        if let Some(conn) = c.borrow().as_ref() {
            return Ok(conn.clone());
        }
        let conn = zbus::block_on(async { if system { Connection::system().await } else { Connection::session().await } })?;
        *c.borrow_mut() = Some(conn.clone());
        Ok(conn)
    })
}

fn forget(system: bool) {
    let cell = if system { &SYSTEM } else { &SESSION };
    cell.with(|c| *c.borrow_mut() = None);
}

pub fn session() -> zbus::Result<Connection> {
    cached(&SESSION, false)
}

pub fn system() -> zbus::Result<Connection> {
    cached(&SYSTEM, true)
}

/// A method call; the reply body is deserialized into R.
pub fn call<B, R>(system_bus: bool, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<R>
where
    B: serde::Serialize + DynamicType,
    R: for<'d> serde::Deserialize<'d> + zbus::zvariant::Type,
{
    let run = |conn: Connection| zbus::block_on(async move { conn.call_method(Some(dest), path, Some(iface), method, body).await });
    let conn = if system_bus { system()? } else { session()? };
    let msg = match run(conn) {
        Ok(m) => m,
        // A connection that broke (bus restarted): reconnect once.
        Err(zbus::Error::InputOutput(_)) => {
            forget(system_bus);
            run(if system_bus { system()? } else { session()? })?
        }
        Err(e) => return Err(e),
    };
    msg.body().deserialize::<R>()
}

/// A method call whose reply is ignored.
pub fn call_void<B>(system_bus: bool, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> zbus::Result<()>
where
    B: serde::Serialize + DynamicType,
{
    let conn = if system_bus { system()? } else { session()? };
    zbus::block_on(async move { conn.call_method(Some(dest), path, Some(iface), method, body).await }).map(|_| ())
}

/// A property of an object (org.freedesktop.DBus.Properties.Get).
pub fn property<R>(system_bus: bool, dest: &str, path: &str, iface: &str, name: &str) -> zbus::Result<R>
where
    R: TryFrom<zbus::OwnedVariant>,
{
    let v: zbus::OwnedVariant = call(system_bus, dest, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
    R::try_from(v).map_err(|_| zbus::Error::Failure(format!("unexpected type for {name}")))
}

/// Names currently on the session bus.
pub fn session_names() -> Vec<String> {
    call::<_, Vec<String>>(false, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ListNames", &()).unwrap_or_default()
}

/// True if a name has an owner on the session bus.
pub fn has_owner(name: &str) -> bool {
    call::<_, bool>(false, "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", &(name,)).unwrap_or(false)
}
