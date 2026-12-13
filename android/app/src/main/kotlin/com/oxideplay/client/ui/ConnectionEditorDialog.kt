package com.oxideplay.client.ui

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Radar
import androidx.compose.material.icons.filled.Visibility
import androidx.compose.material.icons.filled.VisibilityOff
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Slider
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import com.oxideplay.client.data.CodecPreference
import com.oxideplay.client.data.ConnectionProfile
import com.oxideplay.client.data.DisplayScalingHelper
import com.oxideplay.client.data.InputMode
import com.oxideplay.client.data.ResolutionPreset
import com.oxideplay.client.data.ScaleMode
import com.oxideplay.client.nativecore.DiscoveredHost
import com.oxideplay.client.nativecore.OxideNative
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlin.math.roundToInt

@Composable
fun ConnectionEditorDialog(
    initial: ConnectionProfile?,
    screenW: Int,
    screenH: Int,
    onDismiss: () -> Unit,
    onSave: (ConnectionProfile) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val json = remember { Json { ignoreUnknownKeys = true } }
    val (recW, recH) = remember(screenW, screenH) {
        runCatching {
            val pair = OxideNative.recommendResolution(screenW, screenH)
            if (pair.size >= 2) pair[0] to pair[1]
            else DisplayScalingHelper.computeBestResolution(screenW, screenH)
        }.getOrElse {
            DisplayScalingHelper.computeBestResolution(screenW, screenH)
        }
    }

    var name by remember { mutableStateOf(initial?.name ?: "") }
    var host by remember { mutableStateOf(initial?.host ?: "") }
    var portText by remember { mutableStateOf((initial?.port ?: 48010).toString()) }
    var username by remember { mutableStateOf(initial?.username ?: "") }
    var password by remember { mutableStateOf(initial?.password ?: "") }
    var showPassword by remember { mutableStateOf(false) }

    var resolutionPreset by remember {
        mutableStateOf(initial?.resolutionPreset ?: ResolutionPreset.RECOMMENDED)
    }
    var customWText by remember { mutableStateOf((initial?.customWidth ?: recW).toString()) }
    var customHText by remember { mutableStateOf((initial?.customHeight ?: recH).toString()) }
    var scalePercent by remember { mutableIntStateOf(initial?.scalePercent ?: 100) }
    var scaleMode by remember { mutableStateOf(initial?.scaleMode ?: ScaleMode.FIT) }
    var fps by remember { mutableIntStateOf(initial?.fps ?: 60) }
    var bitrateMbps by remember { mutableIntStateOf(initial?.bitrateMbps ?: 20) }
    var codec by remember { mutableStateOf(initial?.codec ?: CodecPreference.AUTO) }
    var inputMode by remember { mutableStateOf(initial?.defaultInputMode ?: InputMode.TRACKPAD) }
    var rumbleEnabled by remember { mutableStateOf(initial?.rumbleEnabled ?: true) }

    var scanning by remember { mutableStateOf(false) }
    var discovered by remember { mutableStateOf<List<DiscoveredHost>>(emptyList()) }
    var errorMsg by remember { mutableStateOf<String?>(null) }

    val (baseW, baseH) = DisplayScalingHelper.resolveBaseResolution(
        preset = resolutionPreset,
        screenW = screenW,
        screenH = screenH,
        customW = customWText.toIntOrNull() ?: recW,
        customH = customHText.toIntOrNull() ?: recH,
    )
    val (effectiveW, effectiveH) = DisplayScalingHelper.applyScalePercent(baseW, baseH, scalePercent)

    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                text = if (initial == null) "New Connection" else "Edit Connection",
                fontWeight = FontWeight.SemiBold,
            )
        },
        text = {
            Column(
                modifier = Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text("Host Details", style = MaterialTheme.typography.labelLarge)
                    OutlinedButton(
                        enabled = !scanning,
                        onClick = {
                            scanning = true
                            scope.launch {
                                val list = withContext(Dispatchers.IO) {
                                    runCatching {
                                        OxideNative.ensureLoaded()
                                        val raw = OxideNative.discoverHosts("255.255.255.255")
                                        json.decodeFromString<List<DiscoveredHost>>(raw)
                                    }.getOrDefault(emptyList())
                                }
                                discovered = list
                                scanning = false
                            }
                        },
                    ) {
                        if (scanning) {
                            CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                            Spacer(Modifier.width(6.dp))
                        } else {
                            Icon(Icons.Default.Radar, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(6.dp))
                        }
                        Text("Scan LAN")
                    }
                }

                if (discovered.isNotEmpty()) {
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        discovered.forEach { d ->
                            FilterChip(
                                selected = host == d.ip,
                                onClick = {
                                    host = d.ip
                                    portText = d.gamePort.toString()
                                    if (name.isBlank()) name = d.hostName
                                },
                                label = { Text("${d.hostName} (${d.ip})") },
                            )
                        }
                    }
                }

                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Connection Name") },
                    placeholder = { Text("Gaming PC") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = host,
                        onValueChange = { host = it; errorMsg = null },
                        label = { Text("Host IP / Domain") },
                        placeholder = { Text("192.168.1.50") },
                        singleLine = true,
                        modifier = Modifier.weight(2.2f),
                    )
                    OutlinedTextField(
                        value = portText,
                        onValueChange = { portText = it.filter { ch -> ch.isDigit() } },
                        label = { Text("Port") },
                        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                }

                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = username,
                        onValueChange = { username = it; errorMsg = null },
                        label = { Text("Username") },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    OutlinedTextField(
                        value = password,
                        onValueChange = { password = it },
                        label = { Text("Password") },
                        singleLine = true,
                        visualTransformation = if (showPassword) VisualTransformation.None else PasswordVisualTransformation(),
                        trailingIcon = {
                            IconButton(onClick = { showPassword = !showPassword }) {
                                Icon(
                                    if (showPassword) Icons.Default.VisibilityOff else Icons.Default.Visibility,
                                    contentDescription = null,
                                )
                            }
                        },
                        modifier = Modifier.weight(1f),
                    )
                }

                HorizontalDivider(modifier = Modifier.padding(vertical = 4.dp))

                Text(
                    text = "Display (Best for screen: ${recW}x${recH}, ${DisplayScalingHelper.aspectLabel(recW, recH)})",
                    style = MaterialTheme.typography.labelLarge,
                    color = MaterialTheme.colorScheme.primary,
                )

                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    ResolutionPreset.entries.forEach { preset ->
                        FilterChip(
                            selected = resolutionPreset == preset,
                            onClick = { resolutionPreset = preset },
                            label = { Text(preset.label) },
                        )
                    }
                }

                if (resolutionPreset == ResolutionPreset.CUSTOM) {
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        OutlinedTextField(
                            value = customWText,
                            onValueChange = { customWText = it.filter { c -> c.isDigit() } },
                            label = { Text("Width") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                        OutlinedTextField(
                            value = customHText,
                            onValueChange = { customHText = it.filter { c -> c.isDigit() } },
                            label = { Text("Height") },
                            keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                            singleLine = true,
                            modifier = Modifier.weight(1f),
                        )
                    }
                }

                Text(
                    text = if (effectiveW > 0) "Battery Scale ($scalePercent% -> ${effectiveW}x${effectiveH})" else "Battery Scale ($scalePercent% -> Host Native)",
                    style = MaterialTheme.typography.labelMedium,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    listOf(100, 75, 50).forEach { pct ->
                        FilterChip(
                            selected = scalePercent == pct,
                            onClick = { scalePercent = pct },
                            label = { Text("$pct%") },
                        )
                    }
                }

                Text("Scaling Mode", style = MaterialTheme.typography.labelMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    ScaleMode.entries.forEach { mode ->
                        FilterChip(
                            selected = scaleMode == mode,
                            onClick = { scaleMode = mode },
                            label = { Text(mode.label) },
                        )
                    }
                }

                Text("FPS & Codec", style = MaterialTheme.typography.labelMedium)
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    listOf(30, 60, 90, 120).forEach { f ->
                        FilterChip(
                            selected = fps == f,
                            onClick = { fps = f },
                            label = { Text("${f}fps") },
                        )
                    }
                    CodecPreference.entries.forEach { c ->
                        FilterChip(
                            selected = codec == c,
                            onClick = { codec = c },
                            label = { Text(c.label) },
                        )
                    }
                }

                Text("Bitrate: $bitrateMbps Mbps", style = MaterialTheme.typography.labelMedium)
                Slider(
                    value = bitrateMbps.toFloat(),
                    onValueChange = { bitrateMbps = it.roundToInt() },
                    valueRange = 4f..60f,
                    modifier = Modifier.height(28.dp),
                )

                Text("Default Input", style = MaterialTheme.typography.labelMedium)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    InputMode.entries.forEach { mode ->
                        FilterChip(
                            selected = inputMode == mode,
                            onClick = { inputMode = mode },
                            label = { Text(mode.label) },
                        )
                    }
                }

                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text("Controller Rumble", style = MaterialTheme.typography.bodyMedium)
                    Switch(checked = rumbleEnabled, onCheckedChange = { rumbleEnabled = it })
                }

                errorMsg?.let {
                    Text(it, color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
                }
            }
        },
        confirmButton = {
            Button(
                onClick = {
                    val cleanHost = host.trim()
                    val cleanUser = username.trim()
                    val parsedPort = portText.toIntOrNull() ?: 48010
                    when {
                        cleanHost.isEmpty() -> errorMsg = "Enter host IP or domain"
                        parsedPort !in 1..65535 -> errorMsg = "Invalid port"
                        cleanUser.isEmpty() -> errorMsg = "Enter username"
                        else -> onSave(
                            ConnectionProfile(
                                id = initial?.id ?: java.util.UUID.randomUUID().toString(),
                                name = name.trim().ifEmpty { cleanHost },
                                host = cleanHost,
                                port = parsedPort,
                                username = cleanUser,
                                password = password,
                                scaleMode = scaleMode,
                                resolutionPreset = resolutionPreset,
                                customWidth = customWText.toIntOrNull()?.coerceIn(640, 3840) ?: recW,
                                customHeight = customHText.toIntOrNull()?.coerceIn(360, 2160) ?: recH,
                                scalePercent = scalePercent,
                                fps = fps,
                                bitrateMbps = bitrateMbps,
                                codec = codec,
                                defaultInputMode = inputMode,
                                rumbleEnabled = rumbleEnabled,
                                lastConnectedEpochMs = initial?.lastConnectedEpochMs ?: 0L,
                            ),
                        )
                    }
                },
            ) {
                Text("Save")
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel")
            }
        },
    )
}
