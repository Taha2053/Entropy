use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zbus::OwnedObjectPath;
use zbus::proxy;

/// D-Bus coordinate type for screen coordinates in AT-SPI.
pub const COORD_TYPE_SCREEN: u32 = 0;

pub const ATSPI_STATE_ACTIVE: usize = 1;
pub const ATSPI_STATE_FOCUSED: usize = 12;
pub const ATSPI_STATE_SELECTED: usize = 23;
pub const ATSPI_STATE_SHOWING: usize = 25;
pub const ATSPI_STATE_VISIBLE: usize = 30;

pub const MAX_NODES: usize = 512;
pub const MAX_CHILDREN_PER_NODE: usize = 256;
pub const MAX_NAME_BYTES: usize = 4096;
pub const MAX_SELECTED_PATHS: usize = 256;
pub const RESOLUTION_TIMEOUT: Duration = Duration::from_millis(150);
/// Upper bound for the read-only accessibility-bus availability check.
pub const AVAILABILITY_TIMEOUT: Duration = Duration::from_millis(150);

const NULL_ACCESSIBLE_PATH: &str = "/org/a11y/atspi/null";

// Qt's GetRoleName calls this role "splitter"; libatspi exposes "split pane".
fn is_split_pane_role(role: &str) -> bool {
    role.eq_ignore_ascii_case("split pane") || role.eq_ignore_ascii_case("splitter")
}

async fn within_deadline<T>(
    limit: Duration,
    timeout_message: &str,
    operation: impl Future<Output = Result<T, AccessibilityError>>,
) -> Result<T, AccessibilityError> {
    let runtime = zruntime::SharedRuntime::current()
        .map_err(|error| AccessibilityError::Communication(error.to_string()))?;
    let mut timer = std::pin::pin!(runtime.sleep(limit));
    let mut operation = std::pin::pin!(operation);
    std::future::poll_fn(|context| {
        if timer.as_mut().poll(context).is_ready() {
            return std::task::Poll::Ready(Err(AccessibilityError::Timeout(
                timeout_message.into(),
            )));
        }
        operation.as_mut().poll(context)
    })
    .await
}

async fn within_resolution_deadline<T>(
    resolution: impl Future<Output = Result<T, AccessibilityError>>,
) -> Result<T, AccessibilityError> {
    within_deadline(
        RESOLUTION_TIMEOUT,
        "accessibility selection exceeded 150 ms",
        resolution,
    )
    .await
}

#[proxy(
    default_service = "org.a11y.Bus",
    default_path = "/org/a11y/bus",
    interface = "org.a11y.Bus"
)]
trait A11yBus {
    fn get_address(&self) -> zbus::Result<String>;
}

#[proxy(
    default_service = "org.a11y.atspi.Registry",
    default_path = "/org/a11y/atspi/accessible/root",
    interface = "org.a11y.atspi.Accessible"
)]
trait Accessible {
    #[zbus(property)]
    fn name(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn child_count(&self) -> zbus::Result<i32>;

    fn get_role_name(&self) -> zbus::Result<String>;
    fn get_child_at_index(&self, index: i32) -> zbus::Result<(String, OwnedObjectPath)>;
    fn get_children(&self) -> zbus::Result<Vec<(String, OwnedObjectPath)>>;
    fn get_state(&self) -> zbus::Result<Vec<u32>>;
}

#[proxy(interface = "org.a11y.atspi.Component")]
trait Component {
    fn get_extents(&self, coord_type: u32) -> zbus::Result<(i32, i32, i32, i32)>;
}

/// Typed error returned when AT-SPI or the D-Bus bus is unavailable.
#[derive(Debug, thiserror::Error)]
pub enum AccessibilityError {
    #[error("Accessibility bus unavailable: {0}")]
    BusUnavailable(String),
    #[error("Session bus error: {0}")]
    SessionBus(#[from] zbus::Error),
    #[error("Communication error: {0}")]
    Communication(String),
    #[error("Resolution timed out: {0}")]
    Timeout(String),
}

/// 2D integer point in screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

impl From<(i32, i32)> for Point {
    fn from((x, y): (i32, i32)) -> Self {
        Self { x, y }
    }
}

impl From<Point> for (i32, i32) {
    fn from(p: Point) -> Self {
        (p.x, p.y)
    }
}

impl From<crate::desktop_trigger::state_machine::Point> for Point {
    fn from(p: crate::desktop_trigger::state_machine::Point) -> Self {
        Self { x: p.x, y: p.y }
    }
}

impl From<Point> for crate::desktop_trigger::state_machine::Point {
    fn from(p: Point) -> Self {
        Self { x: p.x, y: p.y }
    }
}

/// Bounding rectangle in screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn contains_point(&self, p: Point) -> bool {
        self.contains(p.x, p.y)
    }

    pub const fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

impl From<(i32, i32, i32, i32)> for Rect {
    fn from((x, y, width, height): (i32, i32, i32, i32)) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

impl From<Rect> for (i32, i32, i32, i32) {
    fn from(r: Rect) -> Self {
        (r.x, r.y, r.width, r.height)
    }
}

/// Resolved file selection and optional screen anchor extents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSelection {
    pub paths: Vec<PathBuf>,
    pub anchor_extents: Option<Rect>,
}

/// Test whether a bit index is set in an AT-SPI 64-bit state words bitmask.
pub fn has_state(states: &[u32], state_bit: usize) -> bool {
    let word_idx = state_bit / 32;
    let bit_idx = state_bit % 32;
    states
        .get(word_idx)
        .map_or(false, |w| (w & (1 << bit_idx)) != 0)
}

/// Select active pane index from candidate view extents.
///
/// If exactly one pane is present, it is chosen directly.
/// For split view (multiple panes), only the unique pane containing the
/// supplied pointer is chosen. Ambiguous containment (0 or >1 panes) returns None.
pub fn choose_pane(panes: &[Rect], pointer: Point) -> Option<usize> {
    match panes.len() {
        0 => None,
        1 => Some(0),
        _ => {
            let mut matching = Vec::new();
            for (idx, pane) in panes.iter().enumerate() {
                if pane.contains_point(pointer) {
                    matching.push(idx);
                }
            }
            if matching.len() == 1 {
                Some(matching[0])
            } else {
                None
            }
        }
    }
}

/// Validate candidate item basename against path injection, separators, and length.
pub fn validate_item_name(item_name: &str) -> bool {
    let trimmed = item_name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_NAME_BYTES {
        return false;
    }
    if trimmed == "." || trimmed == ".." {
        return false;
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return false;
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return false;
    }
    let mut comps = p.components();
    match comps.next() {
        Some(std::path::Component::Normal(s)) if s == trimmed => {}
        _ => return false,
    }
    comps.next().is_none()
}

/// Reconstruct a path from breadcrumb components and a given home directory.
pub fn reconstruct_base_directory_path(components: &[String], home_dir: &Path) -> Option<PathBuf> {
    if components.is_empty() {
        return None;
    }

    let mut filtered = Vec::new();
    for comp in components {
        let trimmed = comp.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_NAME_BYTES {
            return None;
        }

        let lower = trimmed.to_lowercase();
        // Ignore toolbar edit button and separators
        if lower == "edit mode" || trimmed == ">" || trimmed == "/" || trimmed == "\\" {
            continue;
        }

        // Ignore drive capacity / device labels
        if (lower.contains("gib") || lower.contains("mib") || lower.contains("tib"))
            && lower.contains('(')
        {
            continue;
        }
        if lower.contains("internal drive") || lower.contains("hard drive") {
            continue;
        }

        // Reject non-local / virtual URI schemes
        for scheme in [
            "trash:",
            "search:",
            "filenamesearch:",
            "baloosearch:",
            "timeline:",
            "tags:",
            "recent:",
            "recentdocuments:",
            "sftp:",
            "smb:",
            "ftp:",
            "nfs:",
            "fish:",
            "webdav:",
            "remote:",
            "network:",
        ] {
            if lower.contains(scheme) {
                return None;
            }
        }

        // Generic scheme separator
        if trimmed.contains("://") {
            return None;
        }

        // Explicit virtual folder labels
        if matches!(
            lower.as_str(),
            "trash" | "wastebin" | "search" | "tags" | "recent"
        ) {
            return None;
        }

        filtered.push(trimmed.to_string());
    }

    if filtered.is_empty() {
        return None;
    }

    let first = &filtered[0];
    let candidate = if first == "Home" {
        let mut p = home_dir.to_path_buf();
        for part in &filtered[1..] {
            p.push(part);
        }
        p
    } else if first.starts_with('/') {
        let mut p = PathBuf::from("/");
        for part in &filtered {
            let stripped = part.trim_start_matches('/');
            if !stripped.is_empty() {
                p.push(stripped);
            }
        }
        p
    } else {
        let mut p = PathBuf::from("/");
        for part in &filtered {
            p.push(part);
        }
        p
    };

    if !candidate.is_absolute() {
        return None;
    }

    Some(candidate)
}

/// Reconstruct existing local base directory from breadcrumb push buttons.
pub fn reconstruct_base_directory(components: &[String]) -> Option<PathBuf> {
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/root"));

    let candidate = reconstruct_base_directory_path(components, &home)?;

    // Must exist on disk and be a directory
    match std::fs::metadata(&candidate) {
        Ok(meta) if meta.is_dir() => {
            // Lexically canonicalize base directory
            match candidate.canonicalize() {
                Ok(c) if c.is_dir() => Some(c),
                _ => Some(candidate),
            }
        }
        _ => None,
    }
}

/// Validate item name, enforce lexical containment within base_dir, stat entry,
/// and preserve symlink entry path without resolving away the symlink.
pub fn resolve_item_path(base_dir: &Path, item_name: &str) -> Option<PathBuf> {
    if !validate_item_name(item_name) {
        return None;
    }

    let candidate = base_dir.join(item_name.trim());

    // Lexical containment
    if candidate.parent() != Some(base_dir) {
        return None;
    }

    let metadata = std::fs::symlink_metadata(&candidate).ok()?;
    let file_type = metadata.file_type();
    if file_type.is_file() || file_type.is_dir() {
        Some(candidate)
    } else {
        None
    }
}

pub struct TraversalContext {
    pub deadline: Instant,
    pub nodes_visited: usize,
}

impl TraversalContext {
    pub fn new() -> Self {
        Self {
            deadline: Instant::now() + RESOLUTION_TIMEOUT,
            nodes_visited: 0,
        }
    }

    pub fn check_limit(&mut self) -> bool {
        self.nodes_visited += 1;
        self.nodes_visited > MAX_NODES || Instant::now() >= self.deadline
    }
}

impl Default for TraversalContext {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
struct AppInfo {
    bus_name: String,
    path: OwnedObjectPath,
}

#[derive(Clone, Debug)]
struct FrameInfo {
    bus_name: String,
    path: OwnedObjectPath,
}

#[derive(Clone, Debug)]
struct ViewEntry {
    bus_name: String,
    path: OwnedObjectPath,
    rect: Rect,
}

async fn accessible_proxy<'a>(
    conn: &'a zbus::Connection,
    bus_name: &'a str,
    path: &'a str,
) -> zbus::Result<AccessibleProxy<'a>> {
    let dest = if bus_name.is_empty() {
        "org.a11y.atspi.Registry"
    } else {
        bus_name
    };
    AccessibleProxy::builder(conn)
        .destination(dest)
        .path(path)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn component_proxy<'a>(
    conn: &'a zbus::Connection,
    bus_name: &'a str,
    path: &'a str,
) -> zbus::Result<ComponentProxy<'a>> {
    let dest = if bus_name.is_empty() {
        "org.a11y.atspi.Registry"
    } else {
        bus_name
    };
    ComponentProxy::builder(conn)
        .destination(dest)
        .path(path)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build()
        .await
}

async fn query_name(proxy: &AccessibleProxy<'_>) -> zbus::Result<String> {
    if let Ok(name) = proxy.inner().get_property::<String>("Name").await {
        return Ok(name);
    }
    proxy.name().await
}

async fn query_child_count(proxy: &AccessibleProxy<'_>) -> zbus::Result<i32> {
    if let Ok(count) = proxy.inner().get_property::<i32>("ChildCount").await {
        return Ok(count);
    }
    if let Ok(children) = proxy.get_children().await {
        return Ok(children.len() as i32);
    }
    proxy.child_count().await
}

async fn get_node_children(
    node: &AccessibleProxy<'_>,
    fallback_bus: &str,
    ctx: &mut TraversalContext,
) -> Vec<(String, OwnedObjectPath)> {
    let mut raw = if let Ok(ch) = node.get_children().await {
        if !ch.is_empty() {
            ch
        } else {
            let count = match query_child_count(node).await {
                Ok(c) => c.min(MAX_CHILDREN_PER_NODE as i32),
                Err(_) => 0,
            };
            let mut list = Vec::new();
            for i in 0..count {
                if ctx.check_limit() {
                    break;
                }
                if let Ok(pair) = node.get_child_at_index(i).await {
                    list.push(pair);
                }
            }
            list
        }
    } else {
        let count = match query_child_count(node).await {
            Ok(c) => c.min(MAX_CHILDREN_PER_NODE as i32),
            Err(_) => 0,
        };
        let mut list = Vec::new();
        for i in 0..count {
            if ctx.check_limit() {
                break;
            }
            if let Ok(pair) = node.get_child_at_index(i).await {
                list.push(pair);
            }
        }
        list
    };
    raw.retain(|(_, path)| path.as_str() != NULL_ACCESSIBLE_PATH);

    for (bus, _) in &mut raw {
        if bus.is_empty() {
            *bus = fallback_bus.to_string();
        }
    }
    raw
}

async fn extract_buttons(
    conn: &zbus::Connection,
    bus_name: &str,
    node_path: &str,
    buttons: &mut Vec<String>,
    ctx: &mut TraversalContext,
    depth: usize,
) {
    if depth > 6 || ctx.check_limit() {
        return;
    }

    let node = match accessible_proxy(conn, bus_name, node_path).await {
        Ok(p) => p,
        Err(e) => {
            eprintln!("[extract_buttons] accessible_proxy error on {node_path}: {e}");
            return;
        }
    };

    let mut children = get_node_children(&node, bus_name, ctx).await;
    // Qt's AT-SPI bridge can report ChildCount=0 for toolbar containers while
    // GetChildAtIndex still exposes their children. Probe a small bounded range.
    if children.is_empty() {
        for index in 0..16 {
            match node.get_child_at_index(index).await {
                Ok((child_bus, child_path)) => {
                    if child_path.as_str() == NULL_ACCESSIBLE_PATH {
                        break;
                    }
                    let effective_bus = if child_bus.is_empty() {
                        bus_name.to_string()
                    } else {
                        child_bus
                    };
                    children.push((effective_bus, child_path));
                }
                Err(_) => break,
            }
        }
    }
    for (child_bus, child_path) in children {
        if ctx.check_limit() {
            return;
        }
        if let Ok(child_proxy) = accessible_proxy(conn, &child_bus, child_path.as_str()).await {
            let role = child_proxy.get_role_name().await.unwrap_or_default();
            if role.eq_ignore_ascii_case("push button") || role.eq_ignore_ascii_case("combo box") {
                let (qname, states) =
                    tokio::join!(query_name(&child_proxy), child_proxy.get_state());
                let states = states.unwrap_or_default();
                let is_showing = has_state(&states, ATSPI_STATE_SHOWING)
                    || has_state(&states, ATSPI_STATE_VISIBLE);
                if is_showing || states.is_empty() {
                    let qname = qname.unwrap_or_default();
                    let trimmed = qname.trim();
                    if !trimmed.is_empty() && trimmed.len() <= MAX_NAME_BYTES {
                        buttons.push(trimmed.to_string());
                    }
                }
            } else if role.eq_ignore_ascii_case("filler")
                || role.eq_ignore_ascii_case("panel")
                || is_split_pane_role(&role)
            {
                let mut boxed = Box::pin(extract_buttons(
                    conn,
                    &child_bus,
                    child_path.as_str(),
                    buttons,
                    ctx,
                    depth + 1,
                ));
                boxed.as_mut().await;
            }
        }
    }
}

async fn find_split_panes(
    conn: &zbus::Connection,
    bus_name: &str,
    node_path: &str,
    ctx: &mut TraversalContext,
    depth: usize,
    panes: &mut Vec<(String, String)>,
) {
    if depth > 5 || ctx.check_limit() {
        return;
    }
    let node = match accessible_proxy(conn, bus_name, node_path).await {
        Ok(p) => p,
        Err(_) => return,
    };
    let children = get_node_children(&node, bus_name, ctx).await;
    for (child_bus, child_path) in children {
        if ctx.check_limit() {
            return;
        }
        if let Ok(child_proxy) = accessible_proxy(conn, &child_bus, child_path.as_str()).await {
            let role = child_proxy.get_role_name().await.unwrap_or_default();
            if is_split_pane_role(&role) {
                panes.push((child_bus, child_path.to_string()));
            } else if role.eq_ignore_ascii_case("filler") || role.eq_ignore_ascii_case("panel") {
                let mut boxed = Box::pin(find_split_panes(
                    conn,
                    &child_bus,
                    child_path.as_str(),
                    ctx,
                    depth + 1,
                    panes,
                ));
                boxed.as_mut().await;
            }
        }
    }
}

async fn collect_breadcrumbs(
    conn: &zbus::Connection,
    bus_name: &str,
    toolbar_path: &str,
    ctx: &mut TraversalContext,
) -> Vec<Vec<String>> {
    // Dolphin exposes the current local directory as a named combo box below the
    // main toolbar. Resolve that common case first; walking every toolbar panel
    // can exhaust the strict selection deadline before reaching the location box.
    let mut toolbar_items = Vec::new();
    extract_buttons(conn, bus_name, toolbar_path, &mut toolbar_items, ctx, 0).await;
    let local_paths: Vec<String> = toolbar_items
        .into_iter()
        .filter(|item| {
            let path = Path::new(item);
            path.is_absolute() && path.is_dir()
        })
        .collect();
    if local_paths.len() == 1 {
        return vec![local_paths];
    }

    let mut groups = Vec::new();
    let mut split_panes = Vec::new();
    find_split_panes(conn, bus_name, toolbar_path, ctx, 0, &mut split_panes).await;

    if !split_panes.is_empty() {
        for (sp_bus, sp_path) in split_panes {
            if let Ok(sp_proxy) = accessible_proxy(conn, &sp_bus, sp_path.as_str()).await {
                let sp_count = query_child_count(&sp_proxy)
                    .await
                    .unwrap_or(0)
                    .min(MAX_CHILDREN_PER_NODE as i32);
                eprintln!("  sp_count={sp_count} on {sp_path}");
                for i in 0..sp_count {
                    if ctx.check_limit() {
                        return groups;
                    }
                    if let Ok((pane_bus, pane_path)) = sp_proxy.get_child_at_index(i).await {
                        let mut buttons = Vec::new();
                        extract_buttons(conn, &pane_bus, pane_path.as_str(), &mut buttons, ctx, 0)
                            .await;
                        if !buttons.is_empty() {
                            groups.push(buttons);
                        }
                    }
                }
            }
        }
    } else {
        if let Ok(toolbar) = accessible_proxy(conn, bus_name, toolbar_path).await {
            let children = get_node_children(&toolbar, bus_name, ctx).await;
            for (child_bus, child_path) in children {
                if ctx.check_limit() {
                    return groups;
                }
                if let Ok(child_proxy) =
                    accessible_proxy(conn, &child_bus, child_path.as_str()).await
                {
                    let role = child_proxy.get_role_name().await.unwrap_or_default();
                    if role.eq_ignore_ascii_case("filler") || role.eq_ignore_ascii_case("panel") {
                        let mut buttons = Vec::new();
                        extract_buttons(
                            conn,
                            &child_bus,
                            child_path.as_str(),
                            &mut buttons,
                            ctx,
                            0,
                        )
                        .await;
                        if !buttons.is_empty() {
                            groups.push(buttons);
                        }
                    }
                }
            }
        }
    }
    groups
}

/// AT-SPI selection resolver for Dolphin file manager.
#[derive(Clone, Debug)]
pub struct DolphinResolver {
    conn: zbus::Connection,
}

impl DolphinResolver {
    /// Connect to accessibility bus via session bus `org.a11y.Bus.GetAddress`.
    pub fn connect() -> Result<Self, AccessibilityError> {
        zbus::block_on(Self::connect_async())
    }

    /// Async connection to accessibility bus.
    pub async fn connect_async() -> Result<Self, AccessibilityError> {
        let session_conn = zbus::Connection::session().await.map_err(|e| {
            AccessibilityError::BusUnavailable(format!("Session bus unavailable: {e}"))
        })?;

        let a11y_bus_proxy = A11yBusProxy::new(&session_conn).await.map_err(|e| {
            AccessibilityError::BusUnavailable(format!("org.a11y.Bus unavailable: {e}"))
        })?;

        let addr = match a11y_bus_proxy.get_address().await {
            Ok(addr) if !addr.trim().is_empty() => addr,
            _ => match std::env::var("AT_SPI_BUS_ADDRESS") {
                Ok(addr) if !addr.trim().is_empty() => addr,
                _ => {
                    return Err(AccessibilityError::BusUnavailable(
                        "Failed to acquire accessibility bus address from org.a11y.Bus or AT_SPI_BUS_ADDRESS"
                            .to_string(),
                    ));
                }
            },
        };

        Self::connect_to_address_async(&addr).await
    }

    /// Connect async directly to a specified accessibility bus address.
    pub async fn connect_to_address_async(addr: &str) -> Result<Self, AccessibilityError> {
        let conn = zbus::connection::Builder::address(addr)
            .build()
            .await
            .map_err(|e| {
                AccessibilityError::BusUnavailable(format!(
                    "Cannot connect to a11y bus at {addr}: {e}"
                ))
            })?;

        Ok(Self { conn })
    }

    /// Probe if the accessibility bus is currently reachable on the system.
    pub fn probe_available() -> bool {
        Self::connect().is_ok()
    }

    /// Bounded, read-only reachability check of the accessibility bus.
    ///
    /// Only connects; it never resolves selections or inspects any application.
    /// Returns `false` when the bus is unreachable or the connection exceeds
    /// [`AVAILABILITY_TIMEOUT`].
    pub async fn probe_available_async() -> bool {
        within_deadline(
            AVAILABILITY_TIMEOUT,
            "accessibility bus connection exceeded 150 ms",
            Self::connect_async(),
        )
        .await
        .is_ok()
    }
    /// Resolve selection synchronously within the strict 150 ms deadline.
    pub fn resolve(
        &self,
        pointer: impl Into<Point>,
        active_pid: Option<u32>,
    ) -> Result<Option<ResolvedSelection>, AccessibilityError> {
        let pointer = pointer.into();
        zbus::block_on(self.resolve_async(pointer, active_pid))
    }

    /// Resolve selection asynchronously within deadline and node bounds.
    pub async fn resolve_async(
        &self,
        pointer: Point,
        active_pid: Option<u32>,
    ) -> Result<Option<ResolvedSelection>, AccessibilityError> {
        within_resolution_deadline(self.resolve_selection(pointer, active_pid)).await
    }

    async fn resolve_selection(
        &self,
        pointer: Point,
        active_pid: Option<u32>,
    ) -> Result<Option<ResolvedSelection>, AccessibilityError> {
        if self.conn.is_closed() {
            return Err(AccessibilityError::BusUnavailable(
                "Accessibility bus connection is closed".to_string(),
            ));
        }

        let mut ctx = TraversalContext::new();

        // 1. Accessibility Registry Root
        let root = match AccessibleProxy::new(&self.conn).await {
            Ok(r) => r,
            Err(e) => return Err(AccessibilityError::BusUnavailable(e.to_string())),
        };

        // 2. Locate Dolphin application
        let Some(app) = self.find_dolphin_app(&root, active_pid, &mut ctx).await? else {
            return Ok(None);
        };

        // 3. Locate unique active/focused frame
        let Some(frame) = self.find_active_frame(&app, &mut ctx).await? else {
            return Ok(None);
        };

        // 4. Collect file views and breadcrumbs
        let (views, breadcrumb_groups) = self
            .collect_elements(&frame.bus_name, &frame.path, &mut ctx)
            .await;
        if views.is_empty() || breadcrumb_groups.is_empty() {
            return Ok(None);
        }

        // 5. Pane selection
        let pane_rects: Vec<Rect> = views.iter().map(|v| v.rect).collect();
        let Some(target_idx) = choose_pane(&pane_rects, pointer) else {
            return Ok(None);
        };

        let target_view = &views[target_idx];
        let target_breadcrumbs = if breadcrumb_groups.len() == views.len() {
            &breadcrumb_groups[target_idx]
        } else if views.len() == 1 && breadcrumb_groups.len() == 1 {
            &breadcrumb_groups[0]
        } else {
            return Ok(None);
        };

        // 6. Base directory reconstruction
        let Some(base_dir) = reconstruct_base_directory(target_breadcrumbs) else {
            return Ok(None);
        };

        // 7. Collect selected items
        let selected_items = self.collect_selected_items(target_view, &mut ctx).await;
        if selected_items.is_empty() {
            return Ok(None);
        }
        let mut resolved_paths = Vec::new();
        let mut seen = HashSet::new();
        let mut anchor_extents = None;

        for (name, ext) in selected_items {
            if ctx.check_limit() {
                return Ok(None);
            }

            if let Some(path) = resolve_item_path(&base_dir, &name) {
                if seen.insert(path.clone()) {
                    if anchor_extents.is_none() {
                        anchor_extents = ext;
                    }
                    resolved_paths.push(path);
                    if resolved_paths.len() >= MAX_SELECTED_PATHS {
                        break;
                    }
                }
            } else {
                // Failed safe on untrusted item
                return Ok(None);
            }
        }

        if resolved_paths.is_empty() {
            return Ok(None);
        }

        Ok(Some(ResolvedSelection {
            paths: resolved_paths,
            anchor_extents,
        }))
    }

    async fn find_dolphin_app(
        &self,
        root: &AccessibleProxy<'_>,
        target_pid: Option<u32>,
        ctx: &mut TraversalContext,
    ) -> Result<Option<AppInfo>, AccessibilityError> {
        let child_count = match query_child_count(root).await {
            Ok(c) => c.max(0) as usize,
            Err(e) => return Err(AccessibilityError::BusUnavailable(e.to_string())),
        };

        let limit = child_count.min(MAX_CHILDREN_PER_NODE);
        let mut candidates: Vec<(AppInfo, Option<u32>)> = Vec::new();

        let dbus_proxy = zbus::fdo::DBusProxy::new(&self.conn).await.ok();

        for i in 0..limit {
            if ctx.check_limit() {
                return Ok(None);
            }

            let (bus_name, path) = match root.get_child_at_index(i as i32).await {
                Ok(pair) => pair,
                Err(_) => continue,
            };

            let app_proxy = match accessible_proxy(&self.conn, &bus_name, path.as_str()).await {
                Ok(p) => p,
                Err(_) => continue,
            };

            let name = match query_name(&app_proxy).await {
                Ok(n) => n,
                Err(_) => continue,
            };

            if !name.to_lowercase().contains("dolphin") {
                continue;
            }

            let app_pid = if let Some(dbus) = &dbus_proxy {
                if let Ok(bus_name_parsed) = zbus::names::BusName::try_from(bus_name.as_str()) {
                    dbus.get_connection_unix_process_id(bus_name_parsed)
                        .await
                        .ok()
                } else {
                    None
                }
            } else {
                None
            };

            candidates.push((AppInfo { bus_name, path }, app_pid));
        }

        if let Some(target) = target_pid {
            if let Some((app, _)) = candidates.iter().find(|(_, pid)| *pid == Some(target)) {
                return Ok(Some(app.clone()));
            }
        }

        if candidates.len() == 1 {
            Ok(Some(candidates.remove(0).0))
        } else {
            Ok(None)
        }
    }

    async fn find_active_frame(
        &self,
        app: &AppInfo,
        ctx: &mut TraversalContext,
    ) -> Result<Option<FrameInfo>, AccessibilityError> {
        let app_proxy = match accessible_proxy(&self.conn, &app.bus_name, app.path.as_str()).await {
            Ok(p) => p,
            Err(_) => return Ok(None),
        };

        let child_count = query_child_count(&app_proxy).await.unwrap_or(0).max(0) as usize;
        let limit = child_count.min(MAX_CHILDREN_PER_NODE);
        let mut active_candidates: Vec<(String, OwnedObjectPath)> = Vec::new();

        for i in 0..limit {
            if ctx.check_limit() {
                return Ok(None);
            }

            let (child_bus, path) = match app_proxy.get_child_at_index(i as i32).await {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            let bus_name = if child_bus.is_empty() {
                app.bus_name.clone()
            } else {
                child_bus
            };
            let frame_proxy = match accessible_proxy(&self.conn, &bus_name, path.as_str()).await {
                Ok(p) => p,
                Err(_) => continue,
            };

            let role = frame_proxy.get_role_name().await.unwrap_or_default();
            if !role.eq_ignore_ascii_case("frame") {
                continue;
            }

            let is_active = match frame_proxy.get_state().await {
                Ok(states) => {
                    has_state(&states, ATSPI_STATE_ACTIVE)
                        || has_state(&states, ATSPI_STATE_FOCUSED)
                }
                Err(_) => false,
            };

            drop(frame_proxy);

            if is_active {
                active_candidates.push((bus_name, path));
            }
        }

        if active_candidates.len() == 1 {
            let (bus_name, path) = active_candidates.pop().unwrap();
            Ok(Some(FrameInfo { bus_name, path }))
        } else {
            Ok(None)
        }
    }

    async fn collect_elements(
        &self,
        frame_bus: &str,
        frame_path: &OwnedObjectPath,
        ctx: &mut TraversalContext,
    ) -> (Vec<ViewEntry>, Vec<Vec<String>>) {
        let mut views = Vec::new();
        let mut breadcrumbs = Vec::new();

        let mut queue: std::collections::VecDeque<(String, OwnedObjectPath, usize)> =
            std::collections::VecDeque::from([(frame_bus.to_string(), frame_path.clone(), 0)]);

        while let Some((bus, path, depth)) = queue.pop_front() {
            if depth > 20 || ctx.check_limit() {
                continue;
            }

            let proxy = match accessible_proxy(&self.conn, &bus, path.as_str()).await {
                Ok(p) => p,
                Err(_) => continue,
            };

            // Pipeline independent reads on this node: serial D-Bus round
            // trips across the whole frame can exhaust the selection deadline.
            let (role, name) = tokio::join!(proxy.get_role_name(), query_name(&proxy));
            let role_lower = role.unwrap_or_default().to_lowercase();
            let name = name.unwrap_or_default();
            let trimmed_name = name.trim();
            if role_lower == "combo box" || role_lower == "list item" {
                if trimmed_name.starts_with('/')
                    && (trimmed_name.ends_with('/') || std::path::Path::new(trimmed_name).is_dir())
                {
                    breadcrumbs.push(vec![trimmed_name.to_string()]);
                }
                continue;
            }

            if role_lower == "menu bar" || role_lower == "menu" || role_lower == "popup menu" {
                continue;
            }

            let name_trimmed = name.trim();
            if matches!(
                name_trimmed,
                "Places" | "Folders" | "Information" | "Terminal"
            ) {
                continue;
            }

            if role_lower == "tool bar" && name_trimmed.to_lowercase().contains("main toolbar") {
                let bg = collect_breadcrumbs(&self.conn, &bus, path.as_str(), ctx).await;
                breadcrumbs.extend(bg);
                continue;
            }

            if role_lower == "table" || role_lower == "tree table" {
                if let Ok(comp) = component_proxy(&self.conn, &bus, path.as_str()).await {
                    if let Ok((x, y, w, h)) = comp.get_extents(COORD_TYPE_SCREEN).await {
                        if w > 0 && h > 0 {
                            views.push(ViewEntry {
                                bus_name: bus.clone(),
                                path: path.clone(),
                                rect: Rect::new(x, y, w, h),
                            });
                        }
                    }
                }
                continue;
            }

            let children = get_node_children(&proxy, &bus, ctx).await;
            for (child_bus, child_path) in children {
                if ctx.check_limit() {
                    break;
                }
                queue.push_back((child_bus, child_path, depth + 1));
            }
        }

        (views, breadcrumbs)
    }

    async fn collect_selected_items(
        &self,
        view: &ViewEntry,
        ctx: &mut TraversalContext,
    ) -> Vec<(String, Option<Rect>)> {
        let mut selected = Vec::new();
        let proxy = match accessible_proxy(&self.conn, &view.bus_name, view.path.as_str()).await {
            Ok(p) => p,
            Err(_) => return selected,
        };

        let count = query_child_count(&proxy)
            .await
            .unwrap_or(0)
            .min(MAX_CHILDREN_PER_NODE as i32);
        for i in 0..count {
            if ctx.check_limit() {
                break;
            }

            let (child_bus, child_path) = match proxy.get_child_at_index(i).await {
                Ok(pair) => pair,
                Err(_) => continue,
            };

            let child_proxy =
                match accessible_proxy(&self.conn, &child_bus, child_path.as_str()).await {
                    Ok(p) => p,
                    Err(_) => continue,
                };

            let states = child_proxy.get_state().await.unwrap_or_default();
            if !has_state(&states, ATSPI_STATE_SELECTED) {
                continue;
            }

            let name = match query_name(&child_proxy).await {
                Ok(n) => n,
                Err(_) => continue,
            };

            let mut extents = None;
            if let Ok(comp) = component_proxy(&self.conn, &child_bus, child_path.as_str()).await {
                if let Ok((x, y, w, h)) = comp.get_extents(COORD_TYPE_SCREEN).await {
                    if w > 0 && h > 0 {
                        extents = Some(Rect::new(x, y, w, h));
                    }
                }
            }

            selected.push((name, extents));
            if selected.len() >= MAX_SELECTED_PATHS {
                break;
            }
        }

        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_resolution_times_out_and_drops_inflight_work() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        struct StalledResolution(Arc<AtomicBool>);
        impl Future for StalledResolution {
            type Output = Result<(), AccessibilityError>;
            fn poll(
                self: std::pin::Pin<&mut Self>,
                _: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Self::Output> {
                std::task::Poll::Pending
            }
        }
        impl Drop for StalledResolution {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let result = zbus::block_on(within_resolution_deadline(StalledResolution(Arc::clone(
            &dropped,
        ))));
        assert!(matches!(result, Err(AccessibilityError::Timeout(_))));
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn test_pane_selection_single_pane() {
        let panes = vec![Rect::new(100, 100, 800, 600)];
        assert_eq!(choose_pane(&panes, Point::new(200, 200)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(0, 0)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(1500, 1500)), Some(0));
    }

    #[test]
    fn test_pane_selection_split_contained() {
        let panes = vec![Rect::new(0, 0, 500, 800), Rect::new(500, 0, 500, 800)];
        assert_eq!(choose_pane(&panes, Point::new(250, 400)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(750, 400)), Some(1));
    }

    #[test]
    fn test_pane_selection_split_boundaries() {
        let panes = vec![Rect::new(0, 0, 500, 800), Rect::new(500, 0, 500, 800)];
        assert_eq!(choose_pane(&panes, Point::new(0, 0)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(499, 400)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(500, 400)), Some(1));
        assert_eq!(choose_pane(&panes, Point::new(999, 400)), Some(1));
        assert_eq!(choose_pane(&panes, Point::new(1000, 400)), None);
    }

    #[test]
    fn test_pane_selection_split_overlap() {
        let panes = vec![Rect::new(0, 0, 600, 800), Rect::new(400, 0, 600, 800)];
        // In overlap region [400, 600) -> ambiguous -> None
        assert_eq!(choose_pane(&panes, Point::new(500, 400)), None);
        assert_eq!(choose_pane(&panes, Point::new(200, 400)), Some(0));
        assert_eq!(choose_pane(&panes, Point::new(800, 400)), Some(1));
    }

    #[test]
    fn test_pane_selection_split_outside() {
        let panes = vec![Rect::new(100, 100, 400, 600), Rect::new(600, 100, 400, 600)];
        assert_eq!(choose_pane(&panes, Point::new(50, 300)), None);
        assert_eq!(choose_pane(&panes, Point::new(1100, 300)), None);
        assert_eq!(choose_pane(&panes, Point::new(300, 50)), None);
        assert_eq!(choose_pane(&panes, Point::new(300, 800)), None);
        // In gap between panes [500, 600)
        assert_eq!(choose_pane(&panes, Point::new(550, 300)), None);
    }

    #[test]
    fn test_pane_selection_empty() {
        assert_eq!(choose_pane(&[], Point::new(100, 100)), None);
    }

    #[test]
    fn test_path_safety_hidden_file() {
        let dir = tempfile::tempdir().unwrap();
        let hidden_path = dir.path().join(".hidden_config");
        std::fs::write(&hidden_path, b"test").unwrap();

        let resolved = resolve_item_path(dir.path(), ".hidden_config");
        assert_eq!(resolved, Some(hidden_path));
    }

    #[test]
    fn test_path_safety_unicode_and_spaces() {
        let dir = tempfile::tempdir().unwrap();
        let file_name = "spécial file 2026 #1.txt";
        let file_path = dir.path().join(file_name);
        std::fs::write(&file_path, b"unicode content").unwrap();

        let resolved = resolve_item_path(dir.path(), file_name);
        assert_eq!(resolved, Some(file_path));
    }

    #[test]
    fn test_path_safety_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder_path = dir.path().join("documents");
        std::fs::create_dir(&folder_path).unwrap();

        let resolved = resolve_item_path(dir.path(), "documents");
        assert_eq!(resolved, Some(folder_path));
    }

    #[cfg(unix)]
    #[test]
    fn test_path_safety_rejects_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target_path = dir.path().join("real_target.txt");
        std::fs::write(&target_path, b"payload").unwrap();

        let link_path = dir.path().join("entry_symlink.txt");
        std::os::unix::fs::symlink(&target_path, link_path).unwrap();

        assert_eq!(resolve_item_path(dir.path(), "entry_symlink.txt"), None);
    }

    #[test]
    fn test_path_safety_rejections() {
        let dir = tempfile::tempdir().unwrap();
        let valid_file = dir.path().join("valid.txt");
        std::fs::write(&valid_file, b"content").unwrap();

        // Traversal / escaping
        assert_eq!(resolve_item_path(dir.path(), "../valid.txt"), None);
        assert_eq!(resolve_item_path(dir.path(), "../../etc/passwd"), None);
        assert_eq!(resolve_item_path(dir.path(), "nested/valid.txt"), None);
        assert_eq!(resolve_item_path(dir.path(), "nested\\valid.txt"), None);

        // Absolute path
        assert_eq!(resolve_item_path(dir.path(), "/tmp/valid.txt"), None);

        // Empty / special
        assert_eq!(resolve_item_path(dir.path(), "."), None);
        assert_eq!(resolve_item_path(dir.path(), ".."), None);
        assert_eq!(resolve_item_path(dir.path(), ""), None);
        assert_eq!(resolve_item_path(dir.path(), "   "), None);

        // Missing file
        assert_eq!(resolve_item_path(dir.path(), "missing_file.bin"), None);

        // Extreme length (> 4096 bytes)
        let long_name = "x".repeat(4097);
        assert_eq!(resolve_item_path(dir.path(), &long_name), None);
    }

    #[test]
    fn test_breadcrumb_reconstruction_and_filtering() {
        let home = Path::new("/home/testuser");

        // Home directory mapping
        let bc1 = vec!["Home".into(), "Documents".into(), "Projects".into()];
        assert_eq!(
            reconstruct_base_directory_path(&bc1, home),
            Some(PathBuf::from("/home/testuser/Documents/Projects"))
        );

        // Ignore drive capacity button and edit mode
        let bc2 = vec![
            "Edit mode".into(),
            "Home".into(),
            "244.4 GiB Internal Drive (nvme0n1p3)".into(),
            "Downloads".into(),
        ];
        assert_eq!(
            reconstruct_base_directory_path(&bc2, home),
            Some(PathBuf::from("/home/testuser/Downloads"))
        );

        // Rejection of virtual / remote URI schemes
        for scheme in [
            "trash:/",
            "search:/query",
            "filenamesearch:/foo",
            "baloosearch:/bar",
            "timeline:/today",
            "tags:/important",
            "recent:/doc",
            "sftp://server/path",
            "smb://server/share",
            "ftp://host",
            "http://example.com",
        ] {
            let bc = vec![scheme.to_string(), "subfolder".to_string()];
            assert_eq!(reconstruct_base_directory_path(&bc, home), None);
        }

        // Rejection of explicit virtual folder names
        for bad_name in ["Trash", "wastebin", "search", "Tags", "Recent"] {
            let bc = vec![bad_name.to_string()];
            assert_eq!(reconstruct_base_directory_path(&bc, home), None);
        }
    }

    #[test]
    fn test_atspi_state_bitmask() {
        assert!(has_state(&[1 << ATSPI_STATE_ACTIVE, 0], ATSPI_STATE_ACTIVE));
        assert!(has_state(
            &[1 << ATSPI_STATE_FOCUSED, 0],
            ATSPI_STATE_FOCUSED
        ));
        assert!(has_state(
            &[1 << ATSPI_STATE_SELECTED, 0],
            ATSPI_STATE_SELECTED
        ));
        assert!(has_state(
            &[1 << ATSPI_STATE_SHOWING, 0],
            ATSPI_STATE_SHOWING
        ));
        assert!(has_state(
            &[1 << ATSPI_STATE_VISIBLE, 0],
            ATSPI_STATE_VISIBLE
        ));

        // Historical Qt/Dolphin selection state: 1136924928
        let historical_states = vec![1136924928u32, 0u32];
        assert!(has_state(&historical_states, ATSPI_STATE_SELECTED));
        assert!(has_state(&historical_states, ATSPI_STATE_SHOWING));
        assert!(has_state(&historical_states, ATSPI_STATE_VISIBLE));
        assert!(!has_state(&historical_states, ATSPI_STATE_ACTIVE));
    }
}
