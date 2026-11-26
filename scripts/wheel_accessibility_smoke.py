"""Find native wheel labels through accessibility, never pixels or fixed slots."""
from collections import deque

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib


def action_points():
    queue = deque([Atspi.get_desktop(0)])
    visited = 0
    while queue and visited < 2048:
        node = queue.popleft()
        visited += 1
        try:
            if (node.get_name() == "Entropy actions"
                    and node.get_state_set().contains(Atspi.StateType.SHOWING)):
                return _labels(node)
            for index in range(min(node.get_child_count(), 128)):
                child = node.get_child_at_index(index)
                if child is not None:
                    queue.append(child)
        except GLib.Error:
            continue
    return {}


def _labels(panel):
    queue = deque([panel])
    points = {}
    visited = 0
    while queue and visited < 128:
        node = queue.popleft()
        visited += 1
        try:
            if node.get_role() == Atspi.Role.IMAGE:
                name = node.get_name()
                bounds = node.get_component_iface().get_extents(Atspi.CoordType.SCREEN)
                if name and bounds.width > 0 and bounds.height > 0:
                    points[name] = (bounds.x + bounds.width // 2, bounds.y + bounds.height // 2)
            for index in range(min(node.get_child_count(), 32)):
                child = node.get_child_at_index(index)
                if child is not None:
                    queue.append(child)
        except GLib.Error:
            continue
    return points
