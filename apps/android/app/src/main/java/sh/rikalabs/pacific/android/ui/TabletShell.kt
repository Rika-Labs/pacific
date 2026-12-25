package sh.rikalabs.pacific.android.ui

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandHorizontally
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkHorizontally
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.VerticalDivider
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import sh.rikalabs.pacific.android.core.AppModel
import uniffi.pacific_core.SubagentState

sealed interface InspectorPage {
    data class Companions(val section: CompanionSection?) : InspectorPage
    data class Terminal(val terminalId: String?, val thread: String? = null) : InspectorPage
    data class Subagent(val parent: String, val doc: String, val title: String, val running: Boolean) : InspectorPage
    data class SideThread(val id: String) : InspectorPage
}

@Stable
class TabletShellState {
    var selected by mutableStateOf<String?>(null)
        private set
    var sidebar by mutableStateOf(true)
    var searching by mutableStateOf(false)
    var settings by mutableStateOf<String?>(null)
    var draftToken by mutableIntStateOf(0)
        private set
    var inspectorThread by mutableStateOf<String?>(null)
        private set
    val inspector = mutableStateListOf<InspectorPage>()
    val inspectorShown: Boolean get() = inspectorThread != null && inspector.isNotEmpty()

    fun select(id: String?) {
        selected = id
        if (inspectorShown && inspectorThread != id) {
            if (id == null) hideInspector() else show(id, listOf(InspectorPage.Companions(null)))
        }
    }

    fun newSession() {
        select(null)
        draftToken++
    }

    fun toggleCompanions(threadId: String, section: CompanionSection?) {
        if (inspectorShown && inspectorThread == threadId && inspector.size == 1 && section == null) return hideInspector()
        show(threadId, listOf(InspectorPage.Companions(section)))
    }

    fun push(threadId: String, page: InspectorPage) {
        if (inspectorThread != threadId || inspector.isEmpty()) show(threadId, listOf(InspectorPage.Companions(null)))
        inspector.add(page)
    }

    fun pop() {
        if (inspector.size > 1) inspector.removeAt(inspector.lastIndex) else hideInspector()
    }

    fun hideInspector() {
        inspector.clear()
        inspectorThread = null
    }

    private fun show(threadId: String, pages: List<InspectorPage>) {
        inspectorThread = threadId
        inspector.clear()
        inspector.addAll(pages)
    }
}

@Composable
fun TabletShell(
    model: AppModel,
    shell: TabletShellState,
    roomy: Boolean,
    sidebarWidth: androidx.compose.ui.unit.Dp,
    sidebar: @Composable () -> Unit,
    session: @Composable (String) -> Unit,
    draft: @Composable () -> Unit,
    page: @Composable (threadId: String, page: InspectorPage) -> Unit,
) {
    val sidebarShown = shell.sidebar && !(shell.inspectorShown && !roomy)
    androidx.activity.compose.BackHandler(shell.inspectorShown) { shell.pop() }
    androidx.activity.compose.BackHandler(!shell.inspectorShown && shell.searching) { shell.searching = false }
    Row(Modifier.fillMaxSize().background(MaterialTheme.colorScheme.background)) {
        AnimatedVisibility(sidebarShown, enter = expandHorizontally() + fadeIn(), exit = shrinkHorizontally() + fadeOut()) {
            Row(Modifier.fillMaxHeight()) {
                Box(Modifier.width(sidebarWidth).fillMaxHeight()) { sidebar() }
                VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
            }
        }
        Box(Modifier.weight(1f).fillMaxHeight()) {
            val id = shell.selected
            if (id != null) {
                key(id) { session(id) }
            } else {
                key(shell.draftToken) { draft() }
            }
        }
        AnimatedVisibility(
            shell.inspectorShown,
            enter = expandHorizontally() + fadeIn(),
            exit = shrinkHorizontally() + fadeOut(),
        ) {
            Row(Modifier.fillMaxHeight()) {
                VerticalDivider(color = MaterialTheme.colorScheme.outlineVariant)
                Box(Modifier.width(400.dp).fillMaxHeight().background(MaterialTheme.colorScheme.surfaceContainerLow)) {
                    val thread = shell.inspectorThread
                    val top = shell.inspector.lastOrNull()
                    if (thread != null && top != null) {
                        AnimatedContent(
                            shell.inspector.size to top,
                            transitionSpec = {
                                val forward = targetState.first >= initialState.first
                                (slideInHorizontally { if (forward) it else -it / 3 } + fadeIn()) togetherWith
                                    (slideOutHorizontally { if (forward) -it / 3 else it } + fadeOut())
                            },
                            label = "inspector",
                        ) { (_, p) -> page(thread, p) }
                    }
                }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun InspectorPageContent(model: AppModel, shell: TabletShellState, threadId: String, page: InspectorPage) {
    when (page) {
        is InspectorPage.Companions -> Column(Modifier.fillMaxSize()) {
            val c = rememberCompanions(model, threadId)
            val title = model.row(threadId)?.let { if (it.parentThreadId != null) childHeading(it) else it.title } ?: "Thread"
            Row(Modifier.fillMaxWidth().statusBarsPadding().padding(start = 20.dp, end = 12.dp, top = 8.dp, bottom = 4.dp), verticalAlignment = androidx.compose.ui.Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(title, style = MaterialTheme.typography.titleLargeEmphasized, maxLines = 1, overflow = TextOverflow.Ellipsis)
                    CompanionsSubtitle(c)
                }
                TonalCircleButton(sh.rikalabs.pacific.android.design.ZIcons.Close, "Close", onClick = shell::hideInspector, size = 44.dp, container = MaterialTheme.colorScheme.surfaceContainerHighest)
            }
            Spacer(Modifier.size(8.dp))
            CompanionsContent(
                model,
                threadId,
                title,
                page.section,
                dismissThen = { it() },
                onOpenSubagent = { a ->
                    a.docId?.let { doc -> shell.push(threadId, InspectorPage.Subagent(threadId, doc, a.title, a.state == SubagentState.RUNNING)) }
                },
                onOpenSideThread = { id -> shell.push(threadId, InspectorPage.SideThread(id)) },
                onOpenTerminal = { tab -> shell.push(threadId, InspectorPage.Terminal(tab?.ref?.id)) },
                showTitle = false,
                modifier = Modifier.weight(1f),
            )
        }
        is InspectorPage.Terminal -> TerminalScreen(model, page.thread ?: threadId, terminalId = page.terminalId, onBack = shell::pop, raiseKeyboard = false)
        is InspectorPage.Subagent -> SubagentScreen(
            model,
            parentId = page.parent,
            docId = page.doc,
            title = page.title,
            running = page.running,
            onBack = shell::pop,
            onOpenSubagent = { parent, doc, title, running -> shell.push(threadId, InspectorPage.Subagent(parent, doc, title, running)) },
        )
        is InspectorPage.SideThread -> SessionScreen(
            model,
            page.id,
            onBack = shell::pop,
            onOpenSideThread = { id -> shell.push(threadId, InspectorPage.SideThread(id)) },
            onOpenThread = shell::select,
            onOpenTerminal = { thread, terminal -> shell.push(threadId, InspectorPage.Terminal(terminal, thread)) },
            onOpenSubagent = { parent, doc, title, running -> shell.push(threadId, InspectorPage.Subagent(parent, doc, title, running)) },
        )
    }
}
