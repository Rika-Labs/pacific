package sh.rikalabs.pacific.android.ui

import android.net.Uri
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.FloatingActionButton
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.PlainTooltip
import androidx.compose.material3.SnackbarDuration
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.SnackbarResult
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TooltipAnchorPosition
import androidx.compose.material3.TooltipBox
import androidx.compose.material3.TooltipDefaults
import androidx.compose.material3.rememberDrawerState
import androidx.compose.material3.rememberTooltipState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.key.Key
import androidx.compose.ui.input.key.KeyEventType
import androidx.compose.ui.input.key.isCtrlPressed
import androidx.compose.ui.input.key.isMetaPressed
import androidx.compose.ui.input.key.isShiftPressed
import androidx.compose.ui.input.key.isAltPressed
import androidx.compose.ui.input.key.key
import androidx.compose.ui.input.key.onPreviewKeyEvent
import androidx.compose.ui.input.key.type
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.unit.dp
import androidx.navigation.NavHostController
import androidx.navigation.NavType
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import androidx.navigation.navArgument
import kotlinx.coroutines.launch
import sh.rikalabs.pacific.android.core.AppModel
import sh.rikalabs.pacific.android.design.ZIcon
import sh.rikalabs.pacific.android.design.ZIcons
import sh.rikalabs.pacific.android.design.PacificTheme

@Composable
fun PacificRoot(model: AppModel) {
    val appearance by model.appearance.collectAsState()
    PacificTheme(appearance) {
        Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
            val client by model.client.collectAsState()
            Box(Modifier.fillMaxSize()) {
                AnimatedContent(client != null, transitionSpec = { fadeIn() togetherWith fadeOut() }, label = "root") { signedIn ->
                    if (signedIn) MainNav(model) else SignInScreen(model)
                }
                sh.rikalabs.pacific.android.voice.VoiceHost(model.voice)
            }
        }
    }
}

object Routes {
    const val HOME = "home"
    const val THREAD = "thread/{id}"
    const val NEW = "new"
    const val SEARCH = "search"
    const val SETTINGS = "settings"
    const val ARCHIVED = "archived"
    const val VOICE = "voice"
    const val VOICE_SETTINGS = "voice-settings"
    const val PROVIDERS = "providers?target={target}"
    const val CLOUD = "cloud"
    const val BILLING = "billing"
    const val CLOUD_REPOS = "cloud-repos"
    const val ACCOUNTS = "accounts/{target}?signin={signin}"
    const val WELCOME = "welcome?step={step}"
    const val TERMINAL = "terminal/{thread}?id={id}"
    const val SUBAGENT = "subagent/{parent}/{doc}?title={title}&running={running}"
    fun thread(id: String) = "thread/$id"
    fun providers(target: String?) = "providers" + (target?.let { "?target=${Uri.encode(it)}" } ?: "")
    fun accounts(target: String, signIn: Boolean) = "accounts/${Uri.encode(target)}?signin=$signIn"
    fun welcome(step: String?) = "welcome" + (step?.let { "?step=${Uri.encode(it)}" } ?: "")
    fun terminal(thread: String, id: String?) = "terminal/${Uri.encode(thread)}" + (id?.let { "?id=${Uri.encode(it)}" } ?: "")
    fun subagent(parent: String, doc: String, title: String, running: Boolean) =
        "subagent/${Uri.encode(parent)}/${Uri.encode(doc)}?title=${Uri.encode(title)}&running=$running"
}

@Composable
private fun MainNav(model: AppModel) {
    val nav = rememberNavController()
    val context = androidx.compose.ui.platform.LocalContext.current
    androidx.compose.foundation.layout.BoxWithConstraints(Modifier.fillMaxSize()) {
    val wide = maxWidth >= 700.dp && maxHeight >= 480.dp
    val roomy = maxWidth >= 1100.dp
    val sidebarWidth = if (maxWidth < 1000.dp) 320.dp else 380.dp
    val shell = remember { TabletShellState() }
    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val drawerScope = rememberCoroutineScope()
    var creatingSpace by remember { mutableStateOf(false) }
    val open: (String) -> Unit = { id ->
        if (wide) {
            shell.select(id)
        } else {
            drawerScope.launch { drawerState.close() }
            nav.navigate(Routes.thread(id)) {
                popUpTo(Routes.HOME) { inclusive = false }
                launchSingleTop = true
            }
        }
    }
    LaunchedEffect(wide) {
        if (!wide) {
            val id = shell.selected ?: return@LaunchedEffect
            shell.select(null)
            nav.navigate(Routes.thread(id))
        } else {
            val entry = nav.currentBackStackEntry ?: return@LaunchedEffect
            if (entry.destination.route == Routes.THREAD) {
                val id = entry.arguments?.getString("id")
                nav.popBackStack(Routes.HOME, inclusive = false)
                shell.select(id)
            }
        }
    }
    LaunchedEffect(Unit) {
        val route = model.launch.route ?: return@LaunchedEffect
        val parts = route.split(':')
        when (parts[0]) {
            "new" -> if (wide) shell.newSession() else nav.navigate(Routes.NEW)
            "threads", "drawer" -> if (!wide) drawerScope.launch { drawerState.open() }
            "new-space" -> creatingSpace = true
            "search" -> if (wide) shell.searching = true else nav.navigate(Routes.SEARCH)
            "settings", "more" -> if (wide) shell.settings = Routes.SETTINGS else nav.navigate(Routes.SETTINGS)
            "archived" -> nav.navigate(Routes.ARCHIVED)
            "thread" -> open(route.removePrefix("thread:"))
            "welcome" -> nav.navigate(Routes.welcome(parts.getOrNull(1)))
            "cloud", "billing", "providers", "accounts" -> {
                val target = when {
                    parts[0] == "cloud" && parts.getOrNull(1) == "billing" -> Routes.BILLING
                    parts[0] == "cloud" && parts.getOrNull(1) == "repos" -> Routes.CLOUD_REPOS
                    parts[0] == "cloud" -> Routes.CLOUD
                    parts[0] == "billing" -> Routes.BILLING
                    parts[0] == "providers" -> Routes.providers(parts.getOrNull(1))
                    else -> Routes.accounts(route.removePrefix("accounts:"), signIn = false)
                }
                if (wide) shell.settings = target else nav.navigate(target)
            }
        }
    }
    val client by model.client.collectAsState()
    LaunchedEffect(client) {
        if (client != null && model.launch.route == null && shouldShowOnboarding(context, model)) nav.navigate(Routes.welcome(null))
    }
    LaunchedEffect(Unit) {
        model.voice.stageRequests.collect {
            if (nav.currentDestination?.route != Routes.VOICE) nav.navigate(Routes.VOICE) { launchSingleTop = true }
        }
    }
    var companionPending by rememberSaveable { mutableStateOf(model.launch.companion) }
    var sendPending by rememberSaveable { mutableStateOf(model.launch.sendOnOpen) }

    @Composable
    fun Session(id: String, onBack: () -> Unit, beside: Boolean = false, onOpenDrawer: (() -> Unit)? = null) {
        val launchThread = model.launch.route?.removePrefix("thread:")
        SessionScreen(
            model,
            id,
            onBack = onBack,
            onOpenDrawer = onOpenDrawer,
            onOpenVoice = { nav.navigate(Routes.VOICE) { launchSingleTop = true } },
            onVoiceSettings = { nav.navigate(Routes.VOICE_SETTINGS) },
            onOpenSideThread = { side -> if (beside) shell.push(id, InspectorPage.SideThread(side)) else nav.navigate(Routes.thread(side)) },
            onOpenThread = { thread -> if (beside) shell.select(thread) else nav.navigate(Routes.thread(thread)) },
            onOpenTerminal = { thread, terminal -> if (beside) shell.push(thread, InspectorPage.Terminal(terminal)) else nav.navigate(Routes.terminal(thread, terminal)) },
            onOpenSubagent = { parent, doc, title, running ->
                if (beside) shell.push(id, InspectorPage.Subagent(parent, doc, title, running)) else nav.navigate(Routes.subagent(parent, doc, title, running))
            },
            openCompanion = companionPending?.takeIf { id == launchThread }?.also { companionPending = null },
            sendOnOpen = sendPending?.takeIf { id == launchThread }?.also { sendPending = null },
            onOpenAccounts = { target, signIn -> nav.navigate(Routes.accounts(target.encode(), signIn)) },
            onOpenBilling = { if (wide) shell.settings = Routes.BILLING else nav.navigate(Routes.BILLING) },
            onShowCompanions = if (beside) ({ section -> shell.toggleCompanions(id, section) }) else null,
        )
    }

    val navEntry by nav.currentBackStackEntryAsState()
    val activePhoneThread = navEntry?.takeIf { it.destination.route == Routes.THREAD }?.arguments?.getString("id")
    val drawerGestures = !wide && (navEntry?.destination?.route == Routes.HOME || navEntry?.destination?.route == Routes.THREAD)

    @Composable
    fun AppContent() {
    Box(
        Modifier.fillMaxSize().onPreviewKeyEvent { e ->
            if (e.type != KeyEventType.KeyDown || !(e.isCtrlPressed || e.isMetaPressed)) return@onPreviewKeyEvent false
            val thread = if (wide) shell.selected else activePhoneThread
            when {
                e.key == Key.N -> true.also { if (wide) shell.newSession() else nav.navigate(Routes.NEW) }
                e.key == Key.F && e.isShiftPressed -> true.also { if (wide) shell.searching = true else nav.navigate(Routes.SEARCH) }
                e.key == Key.B && wide -> true.also { shell.sidebar = !shell.sidebar }
                e.key == Key.J && thread != null -> true.also {
                    val live = model.terminals.tabs(thread).firstOrNull { it.isLive }?.ref?.id
                    if (wide) shell.push(thread, InspectorPage.Terminal(live)) else nav.navigate(Routes.terminal(thread, live))
                }
                e.key == Key.Zero && e.isAltPressed && thread != null && wide -> true.also { shell.toggleCompanions(thread, null) }
                else -> false
            }
        },
    ) {
    NavHost(nav, startDestination = Routes.HOME) {
        composable(Routes.HOME) {
            if (!wide) {
                NewSessionScreen(
                    model,
                    onClose = null,
                    onOpenDrawer = { drawerScope.launch { drawerState.open() } },
                    onCreated = { id -> open(id) },
                    onOpenBilling = { nav.navigate(Routes.BILLING) },
                    focusOnAppear = false,
                )
            } else {
                TabletShell(
                    model,
                    shell,
                    roomy = roomy,
                    sidebarWidth = sidebarWidth,
                    sidebar = {
                        if (shell.searching) {
                            SearchScreen(model, onBack = { shell.searching = false }, onOpen = { id ->
                                shell.searching = false
                                open(id)
                            })
                        } else {
                            Home(
                                model,
                                open,
                                selected = shell.selected,
                                onSettings = { shell.settings = Routes.SETTINGS },
                                onSearch = { shell.searching = true },
                                onNew = { shell.newSession() },
                                onNewSpace = { creatingSpace = true },
                                onArchived = { shell.settings = Routes.ARCHIVED },
                                onVoice = { nav.navigate(Routes.VOICE) { launchSingleTop = true } },
                                onVoiceSettings = { nav.navigate(Routes.VOICE_SETTINGS) },
                            )
                        }
                    },
                    session = { id -> Session(id, onBack = { shell.select(null) }, beside = true) },
                    draft = {
                        NewSessionScreen(
                            model,
                            onClose = null,
                            onCreated = { id -> shell.select(id) },
                            onOpenBilling = { shell.settings = Routes.BILLING },
                            focusOnAppear = shell.draftToken > 0,
                        )
                    },
                    page = { thread, page -> InspectorPageContent(model, shell, thread, page) },
                )
            }
        }
        settingsGraph(nav, model, openThread = { id ->
            nav.popBackStack(Routes.HOME, inclusive = false)
            open(id)
        })
        composable(Routes.THREAD) { entry ->
            val id = entry.arguments?.getString("id") ?: return@composable
            val isChild = model.row(id)?.parentThreadId != null
            Session(
                id,
                onBack = { nav.popBackStack() },
                onOpenDrawer = if (!wide && !isChild) ({ drawerScope.launch { drawerState.open() } }) else null,
            )
        }
        composable(
            Routes.TERMINAL,
            arguments = listOf(navArgument("thread") { type = NavType.StringType }, navArgument("id") { type = NavType.StringType; nullable = true }),
        ) { entry ->
            val thread = entry.arguments?.getString("thread") ?: return@composable
            TerminalScreen(
                model,
                thread,
                terminalId = entry.arguments?.getString("id"),
                onBack = { nav.popBackStack() },
                script = if (model.launch.terminalDemo) TERMINAL_DEMO else emptyList(),
            )
        }
        composable(
            Routes.SUBAGENT,
            arguments = listOf(
                navArgument("parent") { type = NavType.StringType },
                navArgument("doc") { type = NavType.StringType },
                navArgument("title") { type = NavType.StringType; defaultValue = "Subagent" },
                navArgument("running") { type = NavType.BoolType; defaultValue = false },
            ),
        ) { entry ->
            val args = entry.arguments ?: return@composable
            SubagentScreen(
                model,
                parentId = args.getString("parent") ?: return@composable,
                docId = args.getString("doc") ?: return@composable,
                title = args.getString("title") ?: "Subagent",
                running = args.getBoolean("running"),
                onBack = { nav.popBackStack() },
                onOpenSubagent = { parent, doc, title, running -> nav.navigate(Routes.subagent(parent, doc, title, running)) },
            )
        }
        composable(Routes.VOICE) {
            sh.rikalabs.pacific.android.voice.VoiceStageScreen(
                model.voice,
                onClose = { nav.popBackStack() },
                onOpenThread = { threadId ->
                    nav.popBackStack()
                    open(threadId)
                },
                wallpaper = model.wallpaper,
            )
        }
        composable(Routes.NEW) {
            NewSessionScreen(
                model,
                onClose = { nav.popBackStack() },
                onCreated = { id ->
                    nav.popBackStack()
                    open(id)
                },
                onOpenBilling = { nav.navigate(Routes.BILLING) },
            )
        }
        composable(Routes.SEARCH) {
            SearchScreen(model, onBack = { nav.popBackStack() }, onOpen = { id ->
                if (wide) nav.popBackStack()
                open(id)
            })
        }
        composable(Routes.WELCOME, arguments = listOf(navArgument("step") { type = NavType.StringType; nullable = true })) { entry ->
            OnboardingScreen(model, entry.arguments?.getString("step")) { startSession ->
                nav.popBackStack()
                if (startSession) {
                    if (wide) shell.newSession() else nav.navigate(Routes.NEW)
                }
            }
        }
    }
    shell.settings?.let { start ->
        SettingsDialog(model, start, onDismiss = { shell.settings = null }, openThread = { id ->
            shell.settings = null
            open(id)
        })
    }
    if (creatingSpace) {
        NewSpaceDialog(
            model,
            onDismiss = { creatingSpace = false },
            onCreated = { id ->
                creatingSpace = false
                open(id)
            },
        )
    }
    Toasts(model, nav)
    }
    }

    if (wide) {
        AppContent()
    } else {
        ModalNavigationDrawer(
            drawerState = drawerState,
            gesturesEnabled = drawerGestures,
            drawerContent = {
                ModalDrawerSheet(
                    drawerContainerColor = MaterialTheme.colorScheme.surfaceContainerLow,
                    windowInsets = WindowInsets(0, 0, 0, 0),
                    modifier = Modifier.width((maxWidth * 0.85f).coerceIn(296.dp, 360.dp)),
                ) {
                    SessionsScreen(
                        model,
                        onOpen = open,
                        onArchived = {
                            drawerScope.launch { drawerState.close() }
                            nav.navigate(Routes.ARCHIVED)
                        },
                        selected = activePhoneThread,
                        onSearch = {
                            drawerScope.launch { drawerState.close() }
                            nav.navigate(Routes.SEARCH)
                        },
                        onSettings = {
                            drawerScope.launch { drawerState.close() }
                            nav.navigate(Routes.SETTINGS)
                        },
                        onNew = {
                            drawerScope.launch { drawerState.close() }
                            nav.popBackStack(Routes.HOME, inclusive = false)
                        },
                        onNewSpace = {
                            drawerScope.launch { drawerState.close() }
                            creatingSpace = true
                        },
                        inDrawer = true,
                        searchActions = {
                            if (sh.rikalabs.pacific.android.voice.rememberVoiceVisible(model.voice)) {
                                sh.rikalabs.pacific.android.voice.VoiceHeaderButton(
                                    model.voice,
                                    onOpenStage = {
                                        drawerScope.launch { drawerState.close() }
                                        nav.navigate(Routes.VOICE) { launchSingleTop = true }
                                    },
                                    onOpenSettings = {
                                        drawerScope.launch { drawerState.close() }
                                        nav.navigate(Routes.VOICE_SETTINGS)
                                    },
                                    size = 40.dp,
                                    container = Color.Transparent,
                                )
                            }
                        },
                    )
                }
            },
        ) {
            AppContent()
        }
    }
    }
}

private val TERMINAL_DEMO = listOf("git log --oneline -5", "cargo test -p pacific-veil")

private fun androidx.navigation.NavGraphBuilder.settingsGraph(
    nav: NavHostController,
    model: AppModel,
    openThread: (String) -> Unit,
    onClose: (() -> Unit)? = null,
) {
    fun back() {
        if (!nav.popBackStack()) onClose?.invoke()
    }
    composable(Routes.SETTINGS) {
        Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
            SettingsScreen(
                model,
                onArchived = { nav.navigate(Routes.ARCHIVED) },
                onOpenVoiceSettings = { nav.navigate(Routes.VOICE_SETTINGS) },
                onBack = ::back,
                onOpenProviders = { nav.navigate(Routes.providers(null)) },
                onOpenCloud = { nav.navigate(Routes.CLOUD) },
                onOpenBilling = { nav.navigate(Routes.BILLING) },
            )
        }
    }
    composable(Routes.ARCHIVED) {
        ArchivedScreen(model, onBack = ::back, onOpen = openThread)
    }
    composable(Routes.VOICE_SETTINGS) {
        sh.rikalabs.pacific.android.voice.VoiceSettingsScreen(model.voice, onBack = ::back)
    }
    composable(Routes.PROVIDERS, arguments = listOf(navArgument("target") { type = NavType.StringType; nullable = true })) { entry ->
        ProvidersScreen(
            model,
            entry.arguments?.getString("target"),
            onBack = ::back,
            onOpenAccounts = { target -> nav.navigate(Routes.accounts(target.encode(), signIn = false)) },
            onOpenCloud = { nav.navigate(Routes.CLOUD) },
        )
    }
    composable(Routes.CLOUD) {
        CloudSettingsScreen(
            model,
            onBack = ::back,
            onOpenBilling = { nav.navigate(Routes.BILLING) },
            onOpenAccounts = { target -> nav.navigate(Routes.accounts(target.encode(), signIn = false)) },
            onOpenRepoPicker = { nav.navigate(Routes.CLOUD_REPOS) },
        )
    }
    composable(Routes.BILLING) {
        BillingScreen(model, onBack = ::back)
    }
    composable(Routes.CLOUD_REPOS) {
        CloudRepoPickerScreen(model, onBack = ::back, onCreated = { back() })
    }
    composable(
        Routes.ACCOUNTS,
        arguments = listOf(navArgument("target") { type = NavType.StringType }, navArgument("signin") { type = NavType.BoolType; defaultValue = false }),
    ) { entry ->
        val target = entry.arguments?.getString("target")?.let { AccountsTarget.decode(it, model::deviceName) } ?: return@composable
        AgentAccountsScreen(model, target, signIn = entry.arguments?.getBoolean("signin") == true, onBack = ::back)
    }
}

@Composable
private fun SettingsDialog(model: AppModel, start: String, onDismiss: () -> Unit, openThread: (String) -> Unit) {
    androidx.compose.ui.window.Dialog(
        onDismissRequest = onDismiss,
        properties = androidx.compose.ui.window.DialogProperties(usePlatformDefaultWidth = false),
    ) {
        val nav = rememberNavController()
        Surface(
            shape = androidx.compose.foundation.shape.RoundedCornerShape(28.dp),
            color = MaterialTheme.colorScheme.background,
            modifier = Modifier.fillMaxWidth(0.9f).widthIn(max = 720.dp).fillMaxHeight(0.92f),
        ) {
            NavHost(nav, startDestination = start) {
                settingsGraph(nav, model, openThread = openThread, onClose = onDismiss)
            }
        }
    }
}

@Composable
private fun androidx.compose.foundation.layout.BoxScope.Toasts(model: AppModel, nav: NavHostController) {
    val host = remember { SnackbarHostState() }
    LaunchedEffect(Unit) {
        model.toasts.collect { toast ->
            host.currentSnackbarData?.dismiss()
            launch {
                val result = host.showSnackbar(toast.message, actionLabel = toast.action, withDismissAction = toast.action != null, duration = SnackbarDuration.Long)
                if (result == SnackbarResult.ActionPerformed) toast.run?.invoke()
            }
        }
    }
    val entry by nav.currentBackStackEntryAsState()
    val inset = when (entry?.destination?.route) {
        Routes.HOME -> 96.dp
        Routes.THREAD, Routes.NEW -> 96.dp
        Routes.TERMINAL, Routes.SUBAGENT -> 72.dp
        Routes.WELCOME -> 120.dp
        else -> 16.dp
    }
    SnackbarHost(host, Modifier.align(Alignment.BottomCenter).imePadding().navigationBarsPadding().padding(bottom = inset))
}

@OptIn(ExperimentalMaterial3ExpressiveApi::class, androidx.compose.material3.ExperimentalMaterial3Api::class)
@Composable
private fun Home(
    model: AppModel,
    open: (String) -> Unit,
    selected: String? = null,
    onSettings: () -> Unit,
    onSearch: () -> Unit,
    onNew: () -> Unit,
    onNewSpace: () -> Unit = {},
    onArchived: () -> Unit,
    onVoice: () -> Unit,
    onVoiceSettings: () -> Unit,
) {
    Box(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.surfaceContainerLow)) {
        SessionsScreen(
            model,
            onOpen = open,
            onArchived = onArchived,
            selected = selected,
            onSearch = onSearch,
            onSettings = onSettings,
            onNew = onNew,
            onNewSpace = onNewSpace,
            inDrawer = true,
            searchActions = {
                if (sh.rikalabs.pacific.android.voice.rememberVoiceVisible(model.voice)) {
                    sh.rikalabs.pacific.android.voice.VoiceHeaderButton(
                        model.voice,
                        onOpenStage = onVoice,
                        onOpenSettings = onVoiceSettings,
                        size = 40.dp,
                        container = Color.Transparent,
                    )
                }
            },
        )
    }
}

@OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)
@Composable
private fun Tip(text: String, content: @Composable () -> Unit) {
    TooltipBox(
        positionProvider = TooltipDefaults.rememberTooltipPositionProvider(TooltipAnchorPosition.Above),
        tooltip = { PlainTooltip { Text(text) } },
        state = rememberTooltipState(),
        content = content,
    )
}
