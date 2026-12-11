-- Runs that ended with their own success or fail, newest first: the
-- dashboard reads the duration of the last one for each job. Without this
-- index, a job whose runs end by a later success or a removal makes the
-- query read all its runs.
CREATE INDEX runs_finished ON runs (job_id, id DESC) WHERE end_reason IN ('success', 'fail');
