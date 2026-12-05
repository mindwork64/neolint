// Pure OSSL API calls only. osApproxEquals has no threat-level check;
// osSlerp is ThreatLevel=None in the OpenSimulator reference.
default
{
    state_entry()
    {
        integer float_match = osApproxEquals(1.0, 1.0, 0.01);
        integer vector_match = osApproxEquals(<0, 0, 0>, <0, 0, 0>);
        rotation rotation_result = osSlerp(ZERO_ROTATION, ZERO_ROTATION, 0.5);
        vector vector_result = osSlerp(ZERO_VECTOR, <1, 1, 1>, 0.5);

        llOwnerSay("NEOLINT-OSSL float=" + (string)float_match
            + " vector=" + (string)vector_match
            + " rotation=" + (string)rotation_result
            + " vector_result=" + (string)vector_result);
    }
}
