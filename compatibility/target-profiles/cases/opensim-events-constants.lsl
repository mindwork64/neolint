// API surface changes are checked against the selected OpenSim snapshot.
default
{
    state_entry()
    {
        integer api_version = OS_APIVERSION;
        llOwnerSay((string)api_version);
    }

    linkset_data(integer action, string name, string value)
    {
        llOwnerSay(name);
    }

    path_update(integer type, list data)
    {
        llOwnerSay((string)type);
    }
}
