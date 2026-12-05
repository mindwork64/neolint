// Baseline LSL API and event surface shared by the Second Life profiles.
integer listen_handle;

default
{
    state_entry()
    {
        key owner = llGetOwner();
        listen_handle = llListen(0, "", owner, "");
        llOwnerSay((string)owner);
    }

    listen(integer channel, string name, key id, string message)
    {
        llOwnerSay(message);
    }
}
