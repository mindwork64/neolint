integer listen_handle;

default
{
    state_entry()
    {
        key owner = llGetOwner();
        listen_handle = llListen(0, "", owner, "");
        llOwnerSay("NEOLINT-OK: standard LSL; owner=" + (string)owner);
    }

    listen(integer channel, string name, key id, string message)
    {
        llOwnerSay("NEOLINT-LISTEN: " + message);
    }
}
