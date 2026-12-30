// The installed host reads membership and deny-only claims from the actual
// console token, never the controller. Only a UAC-filtered administrator has
// the limited-token exception. Unknown elevation types are always denied.
#[unsafe(no_mangle)]
pub extern "system" fn rd_broker_admin_role(elevation: i32, member: i32, deny_only: i32) -> i32 {
    i32::from(matches!(
        (elevation, member, deny_only),
        (1 | 2, 1, 0) | (3, 0, 1)
    ))
}
