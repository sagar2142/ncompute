-- Control plane schema, part 8 (Phase 6): the GPU a migration destination runs the job on.
-- Chosen by the scheduler when the migration starts, sent to the destination with Prewarm /
-- PrepareRestore, and recorded on the destination's execution.
ALTER TABLE migrations ADD COLUMN dest_gpu_index INT CHECK (dest_gpu_index >= 0);
