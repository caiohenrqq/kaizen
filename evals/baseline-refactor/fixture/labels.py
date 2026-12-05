def card_label(title):
    name = title.strip().lower() or "untitled"
    return f"card: {name}"


def menu_label(title):
    name = title.strip().lower() or "untitled"
    return f"menu: {name}"
