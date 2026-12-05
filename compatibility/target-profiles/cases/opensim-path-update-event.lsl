// Compile-time event-surface probe. To observe delivery, use a test region
// with pathfinding enabled and a deliberately configured pathfinding scene.
default
{
    state_entry()
    {
        llOwnerSay("NEOLINT-PATH-UPDATE-READY");
    }

    path_update(integer type, list data)
    {
        llOwnerSay("NEOLINT-PATH-UPDATE type=" + (string)type);
    }
}
