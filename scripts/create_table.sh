#!/usr/bin/env bash
# Create the DynamoDB table with path-index and status-index GSIs.
# Requires: aws CLI configured.
#
# Usage:
#   MEMORY_TABLE_NAME=memory_entries AWS_REGION=us-west-2 ./scripts/create_table.sh

set -euo pipefail

TABLE="${MEMORY_TABLE_NAME:-memory_entries}"
REGION="${AWS_REGION:?set AWS_REGION}"

echo ">>> creating table $TABLE in $REGION"

aws dynamodb create-table \
  --region "$REGION" \
  --table-name "$TABLE" \
  --attribute-definitions \
      AttributeName=user_id,AttributeType=S \
      AttributeName=entry_id,AttributeType=S \
      AttributeName=path,AttributeType=S \
      AttributeName=status,AttributeType=S \
  --key-schema \
      AttributeName=user_id,KeyType=HASH \
      AttributeName=entry_id,KeyType=RANGE \
  --billing-mode PAY_PER_REQUEST \
  --global-secondary-indexes "[
    {
      \"IndexName\": \"path-index\",
      \"KeySchema\": [
        {\"AttributeName\": \"user_id\", \"KeyType\": \"HASH\"},
        {\"AttributeName\": \"path\",    \"KeyType\": \"RANGE\"}
      ],
      \"Projection\": {\"ProjectionType\": \"ALL\"}
    },
    {
      \"IndexName\": \"status-index\",
      \"KeySchema\": [
        {\"AttributeName\": \"user_id\", \"KeyType\": \"HASH\"},
        {\"AttributeName\": \"status\",  \"KeyType\": \"RANGE\"}
      ],
      \"Projection\": {\"ProjectionType\": \"ALL\"}
    }
  ]"

echo ">>> waiting for table to become ACTIVE"
aws dynamodb wait table-exists --region "$REGION" --table-name "$TABLE"
echo ">>> done"
