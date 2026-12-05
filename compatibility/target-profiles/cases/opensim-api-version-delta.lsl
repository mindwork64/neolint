// Three- and four-argument overloads are not present in every API snapshot.
default
{
    state_entry()
    {
        llLinkPlaySound(LINK_THIS, "compatibility-sound", 1.0);
        llLinkPlaySound(LINK_THIS, "compatibility-sound", 1.0, 0);
    }
}
