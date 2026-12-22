package com.lunamobile.client.ui

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationBarItemDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import com.lunamobile.client.capabilities.ClientCapabilitiesDetector
import com.lunamobile.client.capabilities.DeviceMediaCapabilities
import com.lunamobile.client.discovery.DiscoveredHost
import com.lunamobile.client.discovery.HostConnectivityProber
import com.lunamobile.client.discovery.HostConnectivityStatus
import com.lunamobile.client.discovery.HostRepository
import com.lunamobile.client.discovery.LanMdnsDiscovery
import com.lunamobile.client.discovery.SavedHost
import com.lunamobile.client.discovery.StreamPreferences
import com.lunamobile.client.discovery.StreamProfile
import com.lunamobile.client.protocol.LunaProtocolConstants
import com.lunamobile.client.protocol.VideoCodecId
import com.lunamobile.client.ui.components.DesktopHostIcon
import com.lunamobile.client.ui.components.DiscoveredMdnsCard
import com.lunamobile.client.ui.components.HostLobbyCard
import com.lunamobile.client.ui.components.PairingDialog
import com.lunamobile.client.ui.components.PlusIcon
import com.lunamobile.client.ui.components.RefreshIcon
import com.lunamobile.client.ui.components.SlidersIcon
import com.lunamobile.client.ui.components.StreamSettingsScreen
import com.lunamobile.client.ui.theme.LunaColors
import com.lunamobile.client.ui.theme.LunaMobileTheme
import kotlinx.coroutines.launch

private enum class HomeTab(val label: String) {
    Hosts("Hosts"),
    Settings("Configurações"),
}

private data class PairingDialogState(
    val initialHost: SavedHost? = null,
    val prefillName: String = "",
    val prefillLanIp: String = "",
    val prefillTailscaleIp: String = "",
    val prefillPort: Int = LunaProtocolConstants.DEFAULT_CONTROL_PORT,
)

/**
 * Tela principal estilo Moonlight com lobby de hosts LAN/Tailscale, descoberta mDNS automática,
 * pareamento PIN/QR Code e configurações persistidas de streaming adaptadas ao hardware real.
 */
class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val deviceMedia = ClientCapabilitiesDetector.detectDetailed(this)
        val hostRepository = HostRepository(applicationContext)
        val mdnsDiscovery = LanMdnsDiscovery(applicationContext)

        setContent {
            LunaMobileTheme {
                Surface(modifier = Modifier.fillMaxSize(), color = LunaColors.Background) {
                    LunaAppRoot(
                        lifecycle = lifecycle,
                        deviceMedia = deviceMedia,
                        hostRepository = hostRepository,
                        mdnsDiscovery = mdnsDiscovery,
                    )
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun LunaAppRoot(
    lifecycle: Lifecycle,
    deviceMedia: DeviceMediaCapabilities,
    hostRepository: HostRepository,
    mdnsDiscovery: LanMdnsDiscovery,
) {
    val context = LocalContext.current
    val caps = deviceMedia.capabilities
    val supportsHevc = caps.supportedCodecs.contains(VideoCodecId.Hevc)
    val scope = rememberCoroutineScope()
    val snackbarHostState = remember { SnackbarHostState() }

    var activeTab by remember { mutableStateOf(HomeTab.Hosts) }
    var hosts by remember { mutableStateOf(hostRepository.loadHosts()) }
    var streamPrefs by remember {
        mutableStateOf(
            hostRepository.loadStreamPreferences(
                maxRefreshHz = caps.maxRefreshHz,
                supportsHevc = supportsHevc,
            ),
        )
    }
    var connectivityMap by remember { mutableStateOf<Map<String, HostConnectivityStatus>>(emptyMap()) }
    var isRefreshingAll by remember { mutableStateOf(false) }
    var pairingDialogState by remember { mutableStateOf<PairingDialogState?>(null) }

    val discoveredHosts by mdnsDiscovery.hosts.collectAsState()
    val isDiscovering by mdnsDiscovery.isDiscovering.collectAsState()

    fun updatePreferences(next: StreamPreferences) {
        streamPrefs = next
        hostRepository.saveStreamPreferences(next)
    }

    fun probeSingleHost(host: SavedHost) {
        connectivityMap = connectivityMap + (
            host.id to (connectivityMap[host.id]?.copy(isProbing = true)
                ?: HostConnectivityStatus(isProbing = true))
            )
        scope.launch {
            val result = HostConnectivityProber.probeHost(host)
            connectivityMap = connectivityMap + (host.id to result)
        }
    }

    fun probeAllHosts(targetHosts: List<SavedHost>) {
        if (targetHosts.isEmpty()) return
        isRefreshingAll = true
        connectivityMap = targetHosts.associate { host ->
            host.id to (connectivityMap[host.id]?.copy(isProbing = true)
                ?: HostConnectivityStatus(isProbing = true))
        }
        scope.launch {
            val results = HostConnectivityProber.probeAllHosts(targetHosts)
            connectivityMap = connectivityMap + results
            isRefreshingAll = false
        }
    }

    fun launchStream(host: SavedHost, launchPackage: String? = null) {
        if (!host.isPaired || host.certFingerprintSha256.isBlank()) {
            pairingDialogState = PairingDialogState(initialHost = host)
            scope.launch {
                snackbarHostState.showSnackbar(
                    "Pareie \"${host.name}\" via PIN ou QR Code antes de conectar.",
                )
            }
            return
        }
        val status = connectivityMap[host.id]
        val intent = StreamConfigResolver.buildStreamIntent(
            context = context,
            host = host,
            status = status,
            prefs = streamPrefs,
            capabilities = caps,
            launchPackage = launchPackage,
        )
        context.startActivity(intent)
    }

    // Inicia/para descoberta mDNS seguindo o ciclo de vida da Activity
    DisposableEffect(lifecycle, mdnsDiscovery) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> mdnsDiscovery.startDiscovery()
                Lifecycle.Event.ON_STOP -> mdnsDiscovery.stopDiscovery()
                else -> Unit
            }
        }
        lifecycle.addObserver(observer)
        onDispose {
            lifecycle.removeObserver(observer)
            mdnsDiscovery.stopDiscovery()
        }
    }

    // Sonda inicial de conectividade LAN/Tailscale ao abrir o lobby
    LaunchedEffect(Unit) {
        probeAllHosts(hosts)
    }

    // Atualiza hosts salvos automaticamente quando mDNS encontra mudança de IP/GPU/estado
    LaunchedEffect(discoveredHosts) {
        var updatedList = hosts
        for (discovered in discoveredHosts) {
            updatedList = hostRepository.mergeDiscoveredIntoSaved(updatedList, discovered)
        }
        if (updatedList != hosts) {
            hosts = updatedList
            probeAllHosts(updatedList)
        }
    }

    // Filtra hosts descobertos que ainda não estão na lista salva
    val newMdnsHosts = remember(discoveredHosts, hosts) {
        discoveredHosts.filter { discovered ->
            hosts.none { saved ->
                saved.name.equals(discovered.serviceName, ignoreCase = true) ||
                    (discovered.hostAddress.isNotBlank() && saved.lanAddress == discovered.hostAddress) ||
                    (discovered.hostAddress.isNotBlank() && saved.tailscaleAddress == discovered.hostAddress)
            }
        }
    }

    Scaffold(
        containerColor = LunaColors.Background,
        snackbarHost = { SnackbarHost(hostState = snackbarHostState) },
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = LunaColors.Background,
                    titleContentColor = LunaColors.TextPrimary,
                ),
                title = {
                    Column {
                        Text(
                            text = if (activeTab == HomeTab.Hosts) "LunaMobile" else "Configurações",
                            style = MaterialTheme.typography.titleLarge,
                            fontWeight = FontWeight.ExtraBold,
                        )
                        Text(
                            text = "${caps.viewportWidth}×${caps.viewportHeight} • ${caps.maxRefreshHz} Hz • " +
                                if (caps.supportsLowLatencyMediacodec) "Low-Latency" else "API ${caps.androidSdkInt}",
                            style = MaterialTheme.typography.labelSmall,
                            color = LunaColors.TextSecondary,
                        )
                    }
                },
                actions = {
                    if (activeTab == HomeTab.Hosts) {
                        IconButton(
                            onClick = {
                                mdnsDiscovery.restartDiscovery()
                                probeAllHosts(hosts)
                            },
                        ) {
                            if (isRefreshingAll) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(18.dp),
                                    strokeWidth = 2.dp,
                                    color = LunaColors.Primary,
                                )
                            } else {
                                RefreshIcon(
                                    tint = LunaColors.TextSecondary,
                                    modifier = Modifier.size(19.dp),
                                )
                            }
                        }
                        IconButton(onClick = { pairingDialogState = PairingDialogState() }) {
                            PlusIcon(tint = LunaColors.Primary, modifier = Modifier.size(20.dp))
                        }
                    }
                },
            )
        },
        bottomBar = {
            NavigationBar(
                containerColor = LunaColors.Surface,
                contentColor = LunaColors.TextPrimary,
            ) {
                NavigationBarItem(
                    selected = activeTab == HomeTab.Hosts,
                    onClick = { activeTab = HomeTab.Hosts },
                    icon = {
                        DesktopHostIcon(
                            tint = if (activeTab == HomeTab.Hosts) {
                                LunaColors.Primary
                            } else {
                                LunaColors.TextSecondary
                            },
                            modifier = Modifier.size(22.dp),
                        )
                    },
                    label = { Text(HomeTab.Hosts.label) },
                    colors = NavigationBarItemDefaults.colors(
                        indicatorColor = LunaColors.PrimaryMuted,
                        selectedTextColor = LunaColors.Primary,
                        unselectedTextColor = LunaColors.TextSecondary,
                    ),
                )
                NavigationBarItem(
                    selected = activeTab == HomeTab.Settings,
                    onClick = { activeTab = HomeTab.Settings },
                    icon = {
                        SlidersIcon(
                            tint = if (activeTab == HomeTab.Settings) {
                                LunaColors.Primary
                            } else {
                                LunaColors.TextSecondary
                            },
                            modifier = Modifier.size(22.dp),
                        )
                    },
                    label = { Text(HomeTab.Settings.label) },
                    colors = NavigationBarItemDefaults.colors(
                        indicatorColor = LunaColors.PrimaryMuted,
                        selectedTextColor = LunaColors.Primary,
                        unselectedTextColor = LunaColors.TextSecondary,
                    ),
                )
            }
        },
    ) { innerPadding ->
        when (activeTab) {
            HomeTab.Hosts -> HostsLobbyContent(
                modifier = Modifier.padding(innerPadding),
                hosts = hosts,
                connectivityMap = connectivityMap,
                newMdnsHosts = newMdnsHosts,
                isDiscovering = isDiscovering,
                streamPrefs = streamPrefs,
                maxRefreshHz = caps.maxRefreshHz,
                supportsHevc = supportsHevc,
                onSelectProfile = { profile ->
                    updatePreferences(
                        StreamConfigResolver.applyProfilePreset(
                            current = streamPrefs,
                            profile = profile,
                            maxRefreshHz = caps.maxRefreshHz,
                            supportsHevc = supportsHevc,
                        ),
                    )
                },
                onOpenSettingsTab = { activeTab = HomeTab.Settings },
                onOpenFullAndroid = { host -> launchStream(host, launchPackage = null) },
                onLaunchGame = { host, game ->
                    launchStream(host, launchPackage = game.packageName)
                },
                onProbeHost = { host -> probeSingleHost(host) },
                onPairOrEdit = { host -> pairingDialogState = PairingDialogState(initialHost = host) },
                onRemoveHost = { host ->
                    hosts = hostRepository.removeHost(host.id)
                    connectivityMap = connectivityMap - host.id
                    scope.launch {
                        snackbarHostState.showSnackbar("Host removido: ${host.name}")
                    }
                },
                onPairDiscovered = { discovered ->
                    pairingDialogState = PairingDialogState(
                        prefillName = discovered.serviceName,
                        prefillLanIp = discovered.hostAddress,
                        prefillTailscaleIp = discovered.tailscaleAddress.orEmpty(),
                        prefillPort = discovered.port,
                    )
                },
                onAddHostClick = { pairingDialogState = PairingDialogState() },
            )

            HomeTab.Settings -> StreamSettingsScreen(
                modifier = Modifier.padding(innerPadding),
                deviceMedia = deviceMedia,
                preferences = streamPrefs,
                onPreferencesChange = ::updatePreferences,
            )
        }
    }

    pairingDialogState?.let { dialogState ->
        PairingDialog(
            initialHost = dialogState.initialHost,
            prefillName = dialogState.prefillName,
            prefillLanIp = dialogState.prefillLanIp,
            prefillTailscaleIp = dialogState.prefillTailscaleIp,
            prefillPort = dialogState.prefillPort,
            onDismiss = { pairingDialogState = null },
            onSavePairedHost = { savedHost ->
                hosts = hostRepository.upsertHost(savedHost)
                pairingDialogState = null
                probeSingleHost(savedHost)
                scope.launch {
                    snackbarHostState.showSnackbar("Host salvo: ${savedHost.name}")
                }
            },
        )
    }
}

@Composable
private fun HostsLobbyContent(
    modifier: Modifier,
    hosts: List<SavedHost>,
    connectivityMap: Map<String, HostConnectivityStatus>,
    newMdnsHosts: List<DiscoveredHost>,
    isDiscovering: Boolean,
    streamPrefs: StreamPreferences,
    maxRefreshHz: Int,
    supportsHevc: Boolean,
    onSelectProfile: (StreamProfile) -> Unit,
    onOpenSettingsTab: () -> Unit,
    onOpenFullAndroid: (SavedHost) -> Unit,
    onLaunchGame: (SavedHost, com.lunamobile.client.discovery.InstalledGameEntry) -> Unit,
    onProbeHost: (SavedHost) -> Unit,
    onPairOrEdit: (SavedHost) -> Unit,
    onRemoveHost: (SavedHost) -> Unit,
    onPairDiscovered: (DiscoveredHost) -> Unit,
    onAddHostClick: () -> Unit,
) {
    LazyColumn(
        modifier = modifier.fillMaxSize(),
        contentPadding = PaddingValues(horizontal = 16.dp, vertical = 10.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        // Barra rápida de perfil de streaming
        item {
            QuickProfileBar(
                activeProfile = streamPrefs.profile,
                summary = "${streamPrefs.targetFps} FPS • ${streamPrefs.bitrateMbps} Mbps • " +
                    when (streamPrefs.codecPreference) {
                        com.lunamobile.client.discovery.CodecPreference.Auto -> if (supportsHevc) "Auto (HEVC)" else "Auto (H.264)"
                        com.lunamobile.client.discovery.CodecPreference.Hevc -> "HEVC"
                        com.lunamobile.client.discovery.CodecPreference.H264 -> "H.264"
                    },
                maxRefreshHz = maxRefreshHz,
                onSelectProfile = onSelectProfile,
                onOpenSettings = onOpenSettingsTab,
            )
        }

        // Hosts descobertos na LAN via mDNS
        if (newMdnsHosts.isNotEmpty()) {
            item {
                SectionHeader(
                    title = "Descobertos na Rede Local (mDNS)",
                    trailing = if (isDiscovering) "Buscando..." else null,
                )
            }
            items(newMdnsHosts, key = { "mdns-${it.serviceName}" }) { discovered ->
                DiscoveredMdnsCard(
                    host = discovered,
                    onPairClick = { onPairDiscovered(discovered) },
                )
            }
        }

        // Hosts salvos / pareados
        item {
            SectionHeader(
                title = "Meus PCs",
                trailing = if (isDiscovering && newMdnsHosts.isEmpty()) "Radar LAN ativo" else null,
            )
        }

        if (hosts.isEmpty()) {
            item {
                EmptyHostsCard(onAddHostClick = onAddHostClick)
            }
        } else {
            items(hosts, key = { it.id }) { host ->
                HostLobbyCard(
                    host = host,
                    status = connectivityMap[host.id],
                    onOpenFullAndroid = { onOpenFullAndroid(host) },
                    onLaunchGame = { game -> onLaunchGame(host, game) },
                    onProbeHost = { onProbeHost(host) },
                    onPairOrEdit = { onPairOrEdit(host) },
                    onRemoveHost = { onRemoveHost(host) },
                )
            }
        }

        item { Spacer(modifier = Modifier.height(12.dp)) }
    }
}

@Composable
private fun QuickProfileBar(
    activeProfile: StreamProfile,
    summary: String,
    maxRefreshHz: Int,
    onSelectProfile: (StreamProfile) -> Unit,
    onOpenSettings: () -> Unit,
) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            FilterChip(
                selected = activeProfile == StreamProfile.LanMaxQuality,
                onClick = { onSelectProfile(StreamProfile.LanMaxQuality) },
                label = { Text("LAN Máx.", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                modifier = Modifier.weight(1f),
            )
            FilterChip(
                selected = activeProfile == StreamProfile.CellularTailscaleHevc,
                onClick = { onSelectProfile(StreamProfile.CellularTailscaleHevc) },
                label = { Text("4G/5G Tailscale", maxLines = 1, overflow = TextOverflow.Ellipsis) },
                modifier = Modifier.weight(1f),
            )
        }
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(10.dp))
                .background(LunaColors.Surface)
                .clickable(onClick = onOpenSettings)
                .padding(horizontal = 12.dp, vertical = 8.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = "Perfil ativo: $summary",
                style = MaterialTheme.typography.labelSmall,
                color = LunaColors.TextSecondary,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
                modifier = Modifier.weight(1f),
            )
            Spacer(modifier = Modifier.width(8.dp))
            Text(
                text = "Ajustar (${maxRefreshHz}Hz)",
                style = MaterialTheme.typography.labelSmall,
                color = LunaColors.Primary,
                fontWeight = FontWeight.SemiBold,
            )
        }
    }
}

@Composable
private fun SectionHeader(
    title: String,
    trailing: String?,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = 4.dp),
        horizontalArrangement = Arrangement.SpaceBetween,
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text = title,
            style = MaterialTheme.typography.titleSmall,
            fontWeight = FontWeight.Bold,
            color = LunaColors.TextPrimary,
        )
        if (!trailing.isNullOrBlank()) {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(7.dp)
                        .clip(CircleShape)
                        .background(LunaColors.LanTeal),
                )
                Text(
                    text = trailing,
                    style = MaterialTheme.typography.labelSmall,
                    color = LunaColors.TextSecondary,
                )
            }
        }
    }
}

@Composable
private fun EmptyHostsCard(onAddHostClick: () -> Unit) {
    Card(
        modifier = Modifier.fillMaxWidth(),
        shape = RoundedCornerShape(16.dp),
        colors = CardDefaults.cardColors(containerColor = LunaColors.Surface),
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(24.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            DesktopHostIcon(tint = LunaColors.TextMuted, modifier = Modifier.size(36.dp))
            Text(
                text = "Nenhum PC adicionado",
                style = MaterialTheme.typography.titleMedium,
                fontWeight = FontWeight.Bold,
                color = LunaColors.TextPrimary,
            )
            Text(
                text = "Pareie seu LunaMobile Desktop via PIN de 6 dígitos ou colando o payload JSON do QR Code.",
                style = MaterialTheme.typography.bodySmall,
                color = LunaColors.TextSecondary,
            )
            Button(onClick = onAddHostClick) {
                Text("Parear PC")
            }
        }
    }
}
