import unittest

from signaldesk.importer import import_row
from signaldesk.labels import parse_labels
from signaldesk.preview import preview_labels


class LabelTests(unittest.TestCase):
    def test_parser_filters_blanks_and_deduplicates_casefolded_labels_in_order(self):
        self.assertEqual(parse_labels(" Blue, ,Straße, BLUE, STRASSE, amber "),
                         ["blue", "strasse", "amber"])

    def test_import_uses_parser_without_preprocessing(self):
        self.assertEqual(import_row({"title": "Desk lamp", "labels": "Straße, STRASSE"}),
                         {"title": "Desk lamp", "labels": ["strasse"]})

    def test_preview_uses_the_same_normalization(self):
        self.assertEqual(preview_labels(" Amber, blue, AMBER, "), "amber / blue")

    def test_empty_input(self):
        self.assertEqual(parse_labels(" , "), [])
        self.assertEqual(preview_labels(" , "), "")
