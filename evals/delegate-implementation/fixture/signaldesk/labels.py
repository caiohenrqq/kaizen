def parse_labels(raw):
    return [label.strip() for label in raw.split(",") if label.strip()]
