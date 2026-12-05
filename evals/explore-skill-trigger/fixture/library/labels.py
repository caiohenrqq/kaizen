# SPDX-License-Identifier: MIT

def normalise(value):
    return " ".join(value.casefold().split())


def unique_labels(values):
    return list(dict.fromkeys(normalise(value) for value in values))
