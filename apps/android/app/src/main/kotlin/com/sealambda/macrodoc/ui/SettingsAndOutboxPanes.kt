// SPDX-License-Identifier: MPL-2.0
package com.sealambda.macrodoc.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp

@Composable
fun OutboxJobsPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    onRefreshOutbox: () -> Unit,
    onFlushOutboxNow: () -> Unit,
    onScheduleBackgroundSync: () -> Unit,
    onBack: () -> Unit,
) {
    Column(
        modifier = modifier.fillMaxWidth().padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        Text("AFU Outbox Spool & UIDT Sync", style = MaterialTheme.typography.titleLarge)

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Button(
                onClick = onFlushOutboxNow,
                enabled = !uiState.outboxBusy,
            ) {
                Text(if (uiState.outboxBusy) "Flushing..." else "Flush Now")
            }
            OutlinedButton(onClick = onScheduleBackgroundSync) { Text("Schedule UIDT/WM") }
            OutlinedButton(onClick = onRefreshOutbox) { Text("Refresh") }
        }

        uiState.lastFlushSummary?.let { fs ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Text(
                    text =
                        "Last flush: attempted=${fs.attemptedCount}, succeeded=${fs.succeededCount}, deferred=${fs.deferredCount}, failed=${fs.failedCount}",
                    modifier = Modifier.padding(10.dp),
                    style = MaterialTheme.typography.labelMedium,
                )
            }
        }

        LazyColumn(
            modifier = Modifier.weight(1f),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            items(uiState.outboxJobs, key = { it.jobId }) { job ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(12.dp),
                        verticalArrangement = Arrangement.spacedBy(4.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                        ) {
                            Text(
                                text = "${job.targetKind.name} · ${job.targetId}",
                                fontWeight = FontWeight.SemiBold,
                            )
                            Text(
                                text = job.state.name,
                                style = MaterialTheme.typography.labelMedium,
                            )
                        }
                        Text(
                            text =
                                "File: ${job.deterministicFilename} (attempts=${job.attemptCount})",
                            style = MaterialTheme.typography.bodySmall,
                        )
                        job.lastError?.let { err ->
                            Text(
                                text = "Error: $err",
                                color = MaterialTheme.colorScheme.error,
                                style = MaterialTheme.typography.labelSmall,
                            )
                        }
                    }
                }
            }
        }

        Button(onClick = onBack) { Text("Back to Scanner") }
    }
}

@Composable
fun SecurityShieldPane(
    modifier: Modifier,
    uiState: ScannerUiState,
    vaultActions: VaultSyncActions,
    onBack: () -> Unit,
) {
    Column(
        modifier = modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text("Vault Shield & StrongBox Diagnostics", style = MaterialTheme.typography.titleLarge)
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text("Strict Screen Shield (FLAG_SECURE vault-wide)")
            Switch(
                checked = uiState.strictScreenShield,
                onCheckedChange = vaultActions.onToggleStrictScreenShield,
            )
        }
        Button(onClick = vaultActions.onUnlockVault) {
            Text(
                if (uiState.vaultUnlocked) "Re-verify & Drain HPKE Ingress"
                else "Unlock / Provision StrongBox Vault"
            )
        }
        Button(onClick = vaultActions.onGenerateRecoveryKey) {
            Text(
                if (uiState.recoveryKeyConfigured) {
                    "Rotate KEK_recovery & Export MDOCBAK1"
                } else {
                    "Generate KEK_recovery & Export MDOCBAK1"
                }
            )
        }
        OutlinedTextField(
            value = uiState.restoreRecoveryHex,
            onValueChange = vaultActions.onRestoreRecoveryKeyChange,
            label = { Text("Restore KEK_recovery (64-char hex)") },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            visualTransformation = PasswordVisualTransformation(),
        )
        OutlinedButton(
            onClick = { vaultActions.onRestoreRecoveryBackup(uiState.restoreRecoveryHex) },
            enabled = uiState.restoreRecoveryHex.trim().length == 64,
        ) {
            Text("Restore Vault from MDOCBAK1 Backup")
        }
        uiState.recoveryKeyHex?.let { hex ->
            Text(
                "KEK_recovery (shown once, required to restore): $hex",
                style = MaterialTheme.typography.labelMedium,
            )
            OutlinedButton(onClick = { vaultActions.onCopySensitiveValue(hex) }) {
                Text("Copy KEK_recovery (60s Wipe)")
            }
        }
        OutlinedButton(
            onClick = {
                val fp = uiState.ingressFingerprint ?: "StrongBox-Ingress-Unprovisioned"
                vaultActions.onCopySensitiveValue(fp)
            }
        ) {
            Text("Copy Ingress PK Fingerprint (60s Wipe)")
        }
        uiState.ingressFingerprint?.let { fp ->
            Text("PK_ingress SHA-256: $fp", style = MaterialTheme.typography.labelMedium)
        }
        uiState.diagnostics?.let { diag ->
            Card(modifier = Modifier.fillMaxWidth()) {
                Column(
                    modifier = Modifier.padding(12.dp),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    Text(
                        text =
                            "StrongBox=${diag.hasStrongBox} · Biometric=${diag.biometricReady} · AAPM=${diag.advancedProtectionEnabled}",
                        style = MaterialTheme.typography.labelMedium,
                    )
                    Text(diag.diagnosticMessage, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        Button(onClick = onBack) { Text("Done") }
    }
}
