// Compile-only probe. The user functions are intentionally never called,
// so a sound asset is not required in the test object's inventory.
probe_three_arguments()
{
    llLinkPlaySound(LINK_THIS, "neolint-compat-sound", 1.0);
}

probe_four_arguments()
{
    llLinkPlaySound(LINK_THIS, "neolint-compat-sound", 1.0, 0);
}

default
{
    state_entry()
    {
        llOwnerSay("NEOLINT-LLLINKPLAYSOUND-COMPILE-ONLY");
    }
}
