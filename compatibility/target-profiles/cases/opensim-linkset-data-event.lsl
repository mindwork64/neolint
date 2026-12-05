// The object is disposable: this writes one linkset-data key.
default
{
    state_entry()
    {
        integer result = llLinksetDataWrite("neolint.compat.test", "probe");
        llOwnerSay("NEOLINT-LINKSET-WRITE=" + (string)result);
    }

    linkset_data(integer action, string name, string value)
    {
        llOwnerSay("NEOLINT-LINKSET-EVENT action=" + (string)action
            + " name=" + name + " value=" + value);
    }
}
