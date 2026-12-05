// Record the actual constant reported by the selected simulator compiler.
default
{
    state_entry()
    {
        llOwnerSay("NEOLINT-OS-APIVERSION=" + (string)OS_APIVERSION);
    }
}
