from signaldesk.labels import parse_labels


def import_row(row):
    return {"title": row["title"], "labels": parse_labels(row["labels"].lower())}
