#!/usr/bin/env python3
"""
scripts/probe-atspi-dolphin.py

Deterministic probe script to resolve selected file paths from KDE Dolphin using AT-SPI.
Fails safe (returns empty paths and fail_safe_reason) when state is ambiguous,
unsupported (e.g. non-local URIs like trash:/, search:/), or no item is selected.
Never modifies clipboard, focus, or window states.
"""

import argparse
import json
import os
import sys
import time
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple


def build_response(
    success: bool = True,
    paths: Optional[List[str]] = None,
    anchor_extents: Optional[Dict[str, int]] = None,
    latency_ms: float = 0.0,
    fail_safe_reason: Optional[str] = None,
    details: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    return {
        "success": success,
        "paths": paths if paths is not None else [],
        "anchor_extents": anchor_extents,
        "latency_ms": round(latency_ms, 3),
        "fail_safe_reason": fail_safe_reason,
        "details": details if details is not None else {},
    }


def output_result(result: Dict[str, Any], json_output: bool, exit_code: int = 0) -> None:
    if json_output:
        print(json.dumps(result, indent=2))
    else:
        if result["paths"]:
            print(f"Paths ({len(result['paths'])}):")
            for p in result["paths"]:
                print(f"  {p}")
            if result["anchor_extents"]:
                ext = result["anchor_extents"]
                print(f"Anchor extents: x={ext['x']}, y={ext['y']}, width={ext['width']}, height={ext['height']}")
            print(f"Latency: {result['latency_ms']} ms")
        else:
            print(f"No paths resolved. Reason: {result.get('fail_safe_reason')}")
            print(f"Latency: {result['latency_ms']} ms")
    sys.exit(exit_code)


PROBE_TIME_LIMIT = 0.5  # seconds: ProbeContext traversal deadline
ATSPI_CALL_TIMEOUT_MS = int(PROBE_TIME_LIMIT * 1000)  # per-call and startup libAtspi D-Bus timeout


class ProbeContext:
    def __init__(self, time_limit: float = 0.5, max_nodes: int = 1500, max_depth: int = 25):
        self.start_time = time.monotonic()
        self.time_limit = time_limit
        self.max_nodes = max_nodes
        self.max_depth = max_depth
        self.nodes_visited = 0

    def check_deadline(self) -> None:
        self.nodes_visited += 1
        if self.nodes_visited > self.max_nodes:
            raise TimeoutError(f"Traversal exceeded node limit ({self.max_nodes} nodes)")
        if time.monotonic() - self.start_time > self.time_limit:
            raise TimeoutError(f"Probe exceeded time limit ({self.time_limit}s)")

def get_node_states(node: Any) -> set:
    try:
        ss = node.get_state_set()
        if ss:
            return set(ss.get_states())
    except Exception:
        pass
    return set()


def extract_node_text(node: Any, Atspi: Any) -> str:
    # 1. Try Accessible.name
    try:
        name = node.get_name()
        if name and name.strip():
            return name.strip()
    except Exception:
        pass

    # 2. Try Atspi.Text interface
    try:
        ti = node.get_text_iface()
        if ti:
            char_count = Atspi.Text.get_character_count(ti)
            if char_count > 0:
                txt = Atspi.Text.get_text(ti, 0, char_count)
                if txt and txt.strip():
                    return txt.strip()
    except Exception:
        pass

    return ""


def find_dolphin_app(root_desktop: Any, target_pid: Optional[int], ctx: ProbeContext) -> Tuple[Optional[Any], Optional[str]]:
    try:
        child_count = root_desktop.get_child_count()
    except Exception as e:
        return None, f"Failed to get desktop child count: {e}"

    candidates = []
    for i in range(child_count):
        ctx.check_deadline()
        try:
            app = root_desktop.get_child_at_index(i)
            if not app:
                continue
            name = (app.get_name() or "").lower()
            if "dolphin" not in name:
                continue

            app_pid = None
            try:
                app_pid = app.get_process_id()
            except Exception:
                pass

            if target_pid is not None:
                if app_pid == target_pid:
                    return app, None
            else:
                candidates.append((app, app_pid))
        except Exception:
            continue

    if target_pid is not None:
        return None, f"No Dolphin application found matching PID {target_pid}"

    if not candidates:
        return None, "No Dolphin application found in AT-SPI desktop registry"

    if len(candidates) > 1:
        # Multiple Dolphin processes running and no --pid supplied
        return None, f"Multiple Dolphin instances running ({len(candidates)}); disambiguate with --pid"

    return candidates[0][0], None


def find_dolphin_frame(app: Any, ctx: ProbeContext) -> Tuple[Optional[Any], Optional[str]]:
    try:
        child_count = app.get_child_count()
    except Exception as e:
        return None, f"Failed to query Dolphin app children: {e}"

    frames = []
    for i in range(child_count):
        ctx.check_deadline()
        try:
            child = app.get_child_at_index(i)
            if not child:
                continue
            role = child.get_role_name()
            if role == "frame":
                frames.append(child)
        except Exception:
            continue

    if not frames:
        return None, "No frame (window) found for Dolphin application"

    # Single or multiple windows: frame must be ACTIVE or FOCUSED
    import gi
    from gi.repository import Atspi

    active_frames = []
    for f in frames:
        st = get_node_states(f)
        if Atspi.StateType.ACTIVE in st or Atspi.StateType.FOCUSED in st:
            active_frames.append(f)

    if len(active_frames) == 1:
        return active_frames[0], None

    if not active_frames:
        return None, f"Dolphin frame found ({len(frames)}) but is neither active nor focused"

    # If ambiguous, fail safe
    return None, f"Multiple active/focused Dolphin windows found ({len(active_frames)})"


def should_prune_subtree(node: Any, Atspi: Any) -> bool:
    """
    Prune menu bars, popup menus, sidebars (Places, Folders, Information, Terminal),
    combo-box lists, and hidden/non-showing branches to ensure fast traversal under 150ms.
    """
    try:
        role = node.get_role_name() or ""
    except Exception:
        return True

    # Menu bar, menus, popup menus, combo box popup lists
    if role in ("menu bar", "menu", "popup menu", "combo box"):
        return True

    # Check states: prune non-showing / invisible branches
    try:
        states = get_node_states(node)
        if Atspi.StateType.SHOWING in states or Atspi.StateType.VISIBLE in states:
            pass
        elif states:
            # Has states defined but neither SHOWING nor VISIBLE
            return True
    except Exception:
        pass

    # Prune dock/tool panels like Places, Folders, Information, Terminal
    try:
        name = (node.get_name() or "").strip()
        if name in ("Places", "Folders", "Information", "Terminal"):
            return True
    except Exception:
        pass

    return False


def collect_breadcrumbs_from_toolbar(toolbar_node: Any, Atspi: Any, ctx: ProbeContext) -> List[List[str]]:
    """
    Under 'tool bar' named 'Main Toolbar', breadcrumbs are found in:
    tool bar -> split pane -> filler (or nested filler).
    Local breadcrumb components are visible 'push button' names.
    Returns a list of breadcrumb component lists (one per pane).
    """
    breadcrumb_groups: List[List[str]] = []

    def find_split_panes(node: Any, depth: int = 0) -> List[Any]:
        if depth > 5:
            return []
        ctx.check_deadline()
        panes = []
        try:
            child_count = node.get_child_count()
        except Exception:
            return []
        for i in range(child_count):
            c = node.get_child_at_index(i)
            if not c:
                continue
            c_role = c.get_role_name() or ""
            if c_role == "split pane":
                panes.append(c)
            else:
                panes.extend(find_split_panes(c, depth + 1))
        return panes

    def extract_buttons_from_filler(filler_node: Any, depth: int = 0) -> List[str]:
        if depth > 8:
            return []
        ctx.check_deadline()
        buttons = []
        try:
            child_count = filler_node.get_child_count()
        except Exception:
            return []
        for i in range(child_count):
            c = filler_node.get_child_at_index(i)
            if not c:
                continue
            c_role = c.get_role_name() or ""
            c_states = get_node_states(c)
            is_showing = Atspi.StateType.SHOWING in c_states or Atspi.StateType.VISIBLE in c_states
            if not is_showing:
                continue

            if c_role == "push button":
                name = (c.get_name() or "").strip()
                if name:
                    buttons.append(name)
            elif c_role in ("filler", "panel"):
                buttons.extend(extract_buttons_from_filler(c, depth + 1))
        return buttons

    # Find split pane under toolbar
    split_panes = find_split_panes(toolbar_node)
    if split_panes:
        for sp in split_panes:
            try:
                sp_child_count = sp.get_child_count()
            except Exception:
                continue
            for i in range(sp_child_count):
                child = sp.get_child_at_index(i)
                if not child:
                    continue
                c_role = child.get_role_name() or ""
                if c_role in ("filler", "panel"):
                    btns = extract_buttons_from_filler(child)
                    if btns:
                        breadcrumb_groups.append(btns)
    else:
        # Fallback: scan directly under toolbar for filler with breadcrumb push buttons
        try:
            count = toolbar_node.get_child_count()
            for i in range(count):
                c = toolbar_node.get_child_at_index(i)
                if not c:
                    continue
                if (c.get_role_name() or "") in ("filler", "panel"):
                    btns = extract_buttons_from_filler(c)
                    if btns:
                        breadcrumb_groups.append(btns)
        except Exception:
            pass

    return breadcrumb_groups

def collect_dolphin_elements(
    node: Any,
    views: List[Any],
    breadcrumb_groups: List[List[str]],
    ctx: ProbeContext,
    Atspi: Any,
    depth: int = 0,
) -> None:
    ctx.check_deadline()
    if depth > ctx.max_depth:
        return

    if should_prune_subtree(node, Atspi):
        return

    try:
        role = node.get_role_name() or ""
        name = (node.get_name() or "").strip()
    except Exception:
        return

    # Breadcrumb collection: found under tool bar named 'Main Toolbar'
    if role == "tool bar" and "main toolbar" in name.lower():
        try:
            b_groups = collect_breadcrumbs_from_toolbar(node, Atspi, ctx)
            breadcrumb_groups.extend(b_groups)
        except Exception:
            pass
        # Do not recurse further inside Main Toolbar for view tables
        return

    # File-view candidate: 'table' or 'tree table'
    if role in ("table", "tree table"):
        # Check that it's not a sidebar panel
        try:
            parent = node.get_parent()
            p_name = (parent.get_name() or "").strip() if parent else ""
            if p_name not in ("Places", "Folders", "Information", "Terminal"):
                # Check for child table cell
                child_count = node.get_child_count()
                if child_count == 0:
                    views.append(node)
                else:
                    # Check if first child or any child is table cell
                    c0 = node.get_child_at_index(0)
                    if c0 and (c0.get_role_name() or "") in ("table cell", "list item"):
                        views.append(node)
                    else:
                        # In empty folder or header scenario, verify role
                        views.append(node)
        except Exception:
            pass
        # File view tables don't contain other nested file views, so return
        return

    try:
        child_count = node.get_child_count()
    except Exception:
        return

    for i in range(child_count):
        try:
            child = node.get_child_at_index(i)
            if child:
                collect_dolphin_elements(child, views, breadcrumb_groups, ctx, Atspi, depth + 1)
        except Exception:
            continue


def reconstruct_path_from_breadcrumbs(components: List[str]) -> Tuple[Optional[Path], Optional[str]]:
    """
    Reconstruct local path from visible breadcrumb push-button names:
    - ignore drive-capacity/device button (e.g. '244.4 GiB Internal Drive (nvme0n1p3)')
    - ignore 'Edit mode' check box or action names if present
    - prepend '/' to ordinary components
    - map leading 'Home' to $HOME
    - reject components containing URI schemes (search:/, trash:/, sftp://, etc.)
    - reject empty/ambiguous groups
    - reject reconstructed non-directory
    """
    if not components:
        return None, "Empty breadcrumb component list"

    # Filter out known non-path buttons if any leaked into push buttons
    filtered = []
    for c in components:
        c_clean = c.strip()
        if not c_clean:
            continue
        if c_clean.lower() in ("edit mode", ">", "/", "\\"):
            continue
        # Ignore drive capacity / device button: e.g. contains 'Drive (' or 'GiB ' or 'MiB ' or 'TiB '
        # or matches patterns like '... GiB ... (...)' or 'Internal Drive'
        if ("gib" in c_clean.lower() or "mib" in c_clean.lower() or "tib" in c_clean.lower()) and "(" in c_clean:
            continue
        if "internal drive" in c_clean.lower() or "hard drive" in c_clean.lower():
            continue
        filtered.append(c_clean)

    if not filtered:
        return None, "No path components remaining after filtering breadcrumbs"

    # Check for unsupported virtual / network schemes in any component
    for comp in filtered:
        comp_lower = comp.lower()
        for unsupported_scheme in (
            "trash:",
            "search:",
            "filenamesearch:",
            "baloosearch:",
            "timeline:",
            "tags:",
            "sftp:",
            "smb:",
            "ftp:",
            "nfs:",
            "fish:",
            "webdav:",
            "remote:",
            "network:",
        ):
            if unsupported_scheme in comp_lower or comp_lower.startswith(unsupported_scheme):
                return None, f"Unsupported virtual / non-local URI component: {comp}"
        # Also check for generic scheme separator '://'
        if "://" in comp:
            return None, f"Unsupported URI scheme in breadcrumb component: {comp}"
        # Check for Trash or Search explicit breadcrumb names
        if comp_lower in ("trash", "wastebin", "search"):
            return None, f"Unsupported virtual folder component: {comp}"

    # Reconstruct path
    first = filtered[0]
    home_dir = os.environ.get("HOME") or str(Path.home())

    if first == "Home":
        parts = [home_dir] + filtered[1:]
        candidate_str = os.path.sep.join(parts)
    elif first.startswith("/"):
        candidate_str = "/" + "/".join(c.lstrip("/") for c in filtered)
    else:
        # Ordinary local path component sequence: prepend '/'
        candidate_str = "/" + "/".join(filtered)

    # Normalize candidate
    resolved_path = Path(candidate_str).resolve()

    # Verify directory existence on disk
    try:
        if not resolved_path.is_dir():
            return None, f"Reconstructed breadcrumb path does not exist or is not a directory: {resolved_path}"
    except Exception as e:
        return None, f"Cannot stat reconstructed breadcrumb path {resolved_path}: {e}"

    return resolved_path, None


def check_view_focused_item(view: Any, Atspi: Any) -> bool:
    """Return whether this view owns the focused file item.

    Qt may report every split-pane table itself as focused.  The focused child
    cell is the reliable active-pane signal.
    """
    try:
        count = view.get_child_count()
        for i in range(count):
            child = view.get_child_at_index(i)
            if child and Atspi.StateType.FOCUSED in get_node_states(child):
                return True
    except Exception:
        pass
    return False


def check_view_focus(view: Any, Atspi: Any) -> bool:
    states = get_node_states(view)
    if Atspi.StateType.FOCUSED in states:
        return True

    # Check if any descendant/child cell has focus
    try:
        count = view.get_child_count()
        for i in range(count):
            child = view.get_child_at_index(i)
            if child:
                c_states = get_node_states(child)
                if Atspi.StateType.FOCUSED in c_states:
                    return True
    except Exception:
        pass

    return False


def get_selected_items_from_view(view: Any, Atspi: Any) -> List[Tuple[str, Optional[Tuple[int, int, int, int]]]]:
    selected = []
    try:
        count = view.get_child_count()
    except Exception:
        return []

    for i in range(count):
        try:
            child = view.get_child_at_index(i)
            if not child:
                continue

            states = get_node_states(child)
            if Atspi.StateType.SELECTED in states:
                name = child.get_name()
                if not name:
                    continue

                # Query extents if available
                extents_tuple = None
                try:
                    comp = child.get_component_iface()
                    if comp:
                        rect = comp.get_extents(Atspi.CoordType.SCREEN)
                        if rect:
                            extents_tuple = (rect.x, rect.y, rect.width, rect.height)
                except Exception:
                    pass

                selected.append((name, extents_tuple))
        except Exception:
            continue

    return selected


def run_probe(target_pid: Optional[int] = None) -> Dict[str, Any]:
    t_start = time.monotonic()
    ctx = ProbeContext(time_limit=PROBE_TIME_LIMIT, max_nodes=1500, max_depth=25)

    try:
        import gi
        gi.require_version("Atspi", "2.0")
        from gi.repository import Atspi
    except Exception as e:
        # Internal probe error: Atspi missing / environment broken
        raise RuntimeError(f"Failed to import gi.repository.Atspi: {e}")

    try:
        # libAtspi D-Bus calls are synchronous and default to a multi-second timeout per call, so one
        # unresponsive accessible would outlive the probe's own deadline. Bound every call (and the
        # application startup wait) by the probe's own budget, PROBE_TIME_LIMIT seconds, never more.
        # The deadline checks in ProbeContext still run between calls.
        Atspi.set_timeout(ATSPI_CALL_TIMEOUT_MS, ATSPI_CALL_TIMEOUT_MS)
        # Suppress glib / dbus warnings on stderr if possible
        init_res = Atspi.init()
        if init_res != 0:
            # Non-zero from Atspi.init is an internal error
            raise RuntimeError(f"Atspi.init() failed with code {init_res}")
    except Exception as e:
        raise RuntimeError(f"Atspi initialization error: {e}")

    # Desktop root
    try:
        root = Atspi.get_desktop(0)
        if not root:
            return build_response(
                success=True,
                fail_safe_reason="AT-SPI desktop root unavailable (accessibility daemon inactive)",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
            )
    except Exception as e:
        return build_response(
            success=True,
            fail_safe_reason=f"Failed to get AT-SPI desktop root: {e}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    # Locate Dolphin application
    try:
        app, err = find_dolphin_app(root, target_pid, ctx)
        if err or not app:
            return build_response(
                success=True,
                fail_safe_reason=err or "Dolphin application not found",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
            )
    except TimeoutError as te:
        return build_response(
            success=True,
            fail_safe_reason=f"Probe timeout during app discovery: {te}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )
    except Exception as e:
        return build_response(
            success=True,
            fail_safe_reason=f"Error inspecting desktop applications: {e}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    # Locate Frame
    try:
        frame, err = find_dolphin_frame(app, ctx)
        if err or not frame:
            return build_response(
                success=True,
                fail_safe_reason=err or "Dolphin frame not found",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
            )
    except TimeoutError as te:
        return build_response(
            success=True,
            fail_safe_reason=f"Probe timeout during frame discovery: {te}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )
    except Exception as e:
        return build_response(
            success=True,
            fail_safe_reason=f"Error finding Dolphin frame: {e}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    # Targeted traversal: collect view tables and breadcrumb groups
    views: List[Any] = []
    breadcrumb_groups: List[List[str]] = []
    try:
        collect_dolphin_elements(frame, views, breadcrumb_groups, ctx, Atspi=Atspi, depth=0)
    except TimeoutError as te:
        return build_response(
            success=True,
            fail_safe_reason=f"Probe timeout during targeted widget tree traversal: {te}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )
    except Exception as e:
        return build_response(
            success=True,
            fail_safe_reason=f"Error traversing Dolphin widget hierarchy: {e}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    if not views:
        return build_response(
            success=True,
            fail_safe_reason="No Dolphin file view found in window",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    if not breadcrumb_groups:
        return build_response(
            success=True,
            fail_safe_reason="Could not locate breadcrumbs under Main Toolbar in Dolphin window",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    # Handle view pairing and focus in single or split mode
    target_view = None
    target_breadcrumbs: Optional[List[str]] = None

    if len(views) == 1:
        if len(breadcrumb_groups) != 1:
            return build_response(
                success=True,
                fail_safe_reason=(
                    f"Single view requires exactly one breadcrumb group, found {len(breadcrumb_groups)}"
                ),
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={"views_count": 1, "breadcrumbs_count": len(breadcrumb_groups)},
            )
        target_view = views[0]
        target_breadcrumbs = breadcrumb_groups[0]
    else:
        # Split mode: Qt can expose both table widgets as focused. Prefer the
        # pane containing the focused file item; only fall back to table focus
        # when that still identifies exactly one pane.
        focused_item_indices = [
            idx for idx, view in enumerate(views) if check_view_focused_item(view, Atspi)
        ]
        focused_indices = [idx for idx, view in enumerate(views) if check_view_focus(view, Atspi)]
        candidate_indices = (
            focused_item_indices if len(focused_item_indices) == 1 else focused_indices
        )
        if len(candidate_indices) != 1:
            return build_response(
                success=True,
                fail_safe_reason=(
                    f"Split view mode active ({len(views)} views), "
                    f"ambiguous active pane ({len(candidate_indices)} candidates)"
                ),
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={
                    "views_count": len(views),
                    "focused_item_views": len(focused_item_indices),
                    "focused_views": len(focused_indices),
                },
            )

        active_idx = candidate_indices[0]
        target_view = views[active_idx]
        if len(breadcrumb_groups) == len(views):
            target_breadcrumbs = breadcrumb_groups[active_idx]
        elif len(breadcrumb_groups) == 1:
            target_breadcrumbs = breadcrumb_groups[0]
        else:
            return build_response(
                success=True,
                fail_safe_reason=f"Split view pairing ambiguous: {len(views)} views vs {len(breadcrumb_groups)} breadcrumb groups",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={"views_count": len(views), "breadcrumbs_count": len(breadcrumb_groups)},
            )

    # Reconstruct local base path from breadcrumb push buttons
    base_dir, nav_err = reconstruct_path_from_breadcrumbs(target_breadcrumbs)
    if nav_err or base_dir is None:
        return build_response(
            success=True,
            fail_safe_reason=nav_err or "Failed to resolve base directory from breadcrumbs",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
            details={"breadcrumbs": target_breadcrumbs},
        )

    # Collect selected child items from target view
    try:
        selected_items = get_selected_items_from_view(target_view, Atspi)
    except Exception as e:
        return build_response(
            success=True,
            fail_safe_reason=f"Error querying selected items from active view: {e}",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
        )

    if not selected_items:
        return build_response(
            success=True,
            paths=[],
            fail_safe_reason="No items currently selected in focused Dolphin view",
            latency_ms=(time.monotonic() - t_start) * 1000.0,
            details={"base_directory": str(base_dir)},
        )

    # Join, canonicalize, stat, dedupe
    resolved_paths: List[str] = []
    first_extents: Optional[Dict[str, int]] = None

    for item_name, ext_tuple in selected_items:
        # Reject item name unless it is one nonempty basename
        if (
            not item_name
            or "/" in item_name
            or "\\" in item_name
            or os.sep in item_name
            or (os.altsep and os.altsep in item_name)
            or item_name in (".", "..")
            or os.path.isabs(item_name)
            or Path(item_name).name != item_name
        ):
            return build_response(
                success=True,
                paths=[],
                fail_safe_reason=f"Selected item name is invalid or not a safe basename: {item_name!r}",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={"item_name": item_name},
            )

        # Construct lexical path under base_dir without resolving away symlinks
        candidate = base_dir / item_name
        try:
            common = os.path.commonpath([str(base_dir), str(candidate)])
            if os.path.abspath(common) != os.path.abspath(str(base_dir)):
                return build_response(
                    success=True,
                    paths=[],
                    fail_safe_reason=f"Candidate path escapes base directory: {candidate}",
                    latency_ms=(time.monotonic() - t_start) * 1000.0,
                    details={"candidate": str(candidate), "base_directory": str(base_dir)},
                )
        except (ValueError, OSError) as e:
            return build_response(
                success=True,
                paths=[],
                fail_safe_reason=f"Failed commonpath verification for {candidate}: {e}",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={"candidate": str(candidate), "base_directory": str(base_dir)},
            )

        try:
            st = os.stat(candidate)
        except (OSError, ValueError) as oe:
            # File does not exist on disk or cannot be stat'd -> fail safe
            return build_response(
                success=True,
                paths=[],
                fail_safe_reason=f"Selected item cannot be stat'd at {candidate}: {oe}",
                latency_ms=(time.monotonic() - t_start) * 1000.0,
                details={"candidate": str(candidate), "item_name": item_name},
            )

        resolved_paths.append(str(candidate))
        if first_extents is None and ext_tuple is not None:
            first_extents = {
                "x": ext_tuple[0],
                "y": ext_tuple[1],
                "width": ext_tuple[2],
                "height": ext_tuple[3],
            }

    # Deduplicate preserving order
    deduped_paths = list(dict.fromkeys(resolved_paths))

    elapsed_ms = (time.monotonic() - t_start) * 1000.0
    return build_response(
        success=True,
        paths=deduped_paths,
        anchor_extents=first_extents,
        latency_ms=elapsed_ms,
        fail_safe_reason=None,
        details={
            "base_directory": str(base_dir),
            "selection_count": len(deduped_paths),
            "nodes_visited": ctx.nodes_visited,
        },
    )


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Probe selected file paths in KDE Dolphin using AT-SPI (read-only, fail-safe)."
    )
    parser.add_argument(
        "--pid",
        type=int,
        default=None,
        help="Optional Dolphin process ID to target specific instance",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        default=True,
        help="Output structured JSON response (default: True)",
    )
    parser.add_argument(
        "--no-json",
        dest="json",
        action="store_false",
        help="Output plain human-readable response",
    )

    args = parser.parse_args()

    try:
        result = run_probe(target_pid=args.pid)
        output_result(result, json_output=args.json, exit_code=0)
    except Exception as e:
        # Nonzero exit code ONLY on internal probe error
        err_res = build_response(
            success=False,
            paths=[],
            fail_safe_reason=f"Internal probe exception: {e}",
            details={"error_type": type(e).__name__},
        )
        output_result(err_res, json_output=args.json, exit_code=1)


if __name__ == "__main__":
    main()
