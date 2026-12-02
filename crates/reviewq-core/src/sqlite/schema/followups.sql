CREATE TABLE review_handled_followup_results (
    result_ordinal INTEGER PRIMARY KEY REFERENCES followup_results(ordinal)
) STRICT;
