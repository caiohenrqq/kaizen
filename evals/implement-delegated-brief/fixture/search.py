def terms(raw):
    return sorted(label.lower() for label in raw.split(","))
