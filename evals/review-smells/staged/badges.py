def staff_badge(is_active, is_verified, is_staff):
    if is_active:
        if is_verified:
            if is_staff:
                # return "Team"
                return "Staff"
    return None
