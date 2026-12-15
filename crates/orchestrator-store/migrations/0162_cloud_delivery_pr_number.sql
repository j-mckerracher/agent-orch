ALTER TABLE tasks ADD COLUMN delivery_pr_number INTEGER CHECK (delivery_pr_number BETWEEN 1 AND 999999);
