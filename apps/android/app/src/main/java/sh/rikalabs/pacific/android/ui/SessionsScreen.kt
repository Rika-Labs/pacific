package sh.rikalabs.pacific.android.ui

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExperimentalMaterial3ExpressiveApi
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.IconButton
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedListItem
import androidx.compose.material3.Surface
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.SwipeToDismissBoxValue
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.pulltorefresh.PullToRefreshDefaults
import androidx.compose.material3.pulltorefresh.rememberPullToRefreshState
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import sh.rikalabs.pacific.android.core.AppModel
import sh.rikalabs.pacific.android.core.projectGroups
import sh.rikalabs.pacific.android.design.HarnessMark
import sh.rikalabs.pacific.android.design.LocalDarkTheme
import sh.rikalabs.pacific.android.design.ZIcon
import sh.rikalabs.pacific.android.design.ZIcons
import uniffi.pacific_core.ConnectivityState
import uniffi.pacific_core.PullRequestState
import uniffi.pacific_core.SessionRow
import uniffi.pacific_core.ThreadIndicator
import uniffi.pacific_core.WorkspaceSnapshot

private enum class Filter(val label: String) { All("All"), NeedsYou("Needs you"), Working("Working"), Pinned("Pinned") }

fun liveSummary(ws: WorkspaceSnapshot): String? {
    val (working, awaiting) = liveCounts(ws)
    val parts = listOfNotNull(
        if (working > 0) "$working working" else null,
        if (awaiting > 0) "$awaiting need${if (awaiting == 1) "s" else ""} you" else null,
    )
    return parts.joinToString(" · ").ifEmpty { null }
}

private fun frontRows(ws: WorkspaceSnapshot): List<SessionRow> {
    val seen = HashSet<String>()
    return (ws.front.spaces + ws.front.pinned + ws.front.sections.flatMap { it.sessions } + ws.front.recent).filter { seen.add(it.id) }
}

private fun liveCounts(ws: WorkspaceSnapshot): Pair<Int, Int> {
    val rows = frontRows(ws)
    return rows.count { it.indicator == ThreadIndicator.WORKING || it.indicator == ThreadIndicator.WAITING } to rows.count { it.indicator == ThreadIndicator.AWAITING_INPUT }
}

@Composable
fun SpaceMark(size: Dp = 18.dp, tint: Color = MaterialTheme.colorScheme.onSurfaceVariant, modifier: Modifier = Modifier) {
    Canvas(modifier.size(size)) {
        val stroke = Stroke(width = (size.toPx() * 0.085f).coerceAtLeast(1.4f))
        val center = Offset(this.size.width / 2f, this.size.height / 2f)
        drawCircle(color = tint, radius = this.size.minDimension * 0.36f, center = center, style = stroke)
        drawCircle(color = tint, radius = this.size.minDimension * 0.14f, center = center, style = stroke)
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun SessionsScreen(
    model: AppModel,
    onOpen: (String) -> Unit,
    onArchived: () -> Unit,
    selected: String? = null,
    onSearch: () -> Unit = {},
    onSettings: () -> Unit = {},
    onNew: (() -> Unit)? = null,
    onNewSpace: (() -> Unit)? = null,
    inDrawer: Boolean = false,
    searchActions: @Composable RowScope.() -> Unit = {},
) {
    val workspace by model.workspace.collectAsState()
    val connectivity by model.connectivity.collectAsState()
    val groupByProject by model.groupByProject.collectAsState()
    val collapsedGroups by model.collapsed.collectAsState()
    var filter by rememberSaveable { mutableStateOf(Filter.All) }
    val scope = rememberCoroutineScope()
    var newSection by remember { mutableStateOf<String?>(null) }
    var renameSection by remember { mutableStateOf<uniffi.pacific_core.SectionView?>(null) }
    var reorder by remember { mutableStateOf(false) }
    var refreshing by remember { mutableStateOf(false) }
    var optionsOpen by remember { mutableStateOf(false) }
    val pull = rememberPullToRefreshState()
    val ws = workspace
    val counts = remember(ws) { ws?.let { liveCounts(it) } ?: (0 to 0) }

    val subtitle = when {
        connectivity?.state == ConnectivityState.OFFLINE -> "Offline"
        connectivity?.state == ConnectivityState.RECONNECTING -> "Reconnecting…"
        model.isDemo -> "Demo workspace"
        else -> null
    }

    val userSections = ws?.front?.sections
    val actions = remember(model, onOpen, selected, userSections) {
        RowActions(
            model = model,
            onOpen = onOpen,
            archive = { row -> model.archive(row.id) },
            sections = userSections.orEmpty().map { it.id to it.name },
            newSection = { threadId -> newSection = threadId ?: "" },
            selected = selected,
        )
    }

    val list = androidx.compose.foundation.lazy.rememberLazyListState()
    val containerColor = if (inDrawer) MaterialTheme.colorScheme.surfaceContainerLow else MaterialTheme.colorScheme.background

    Column(Modifier.fillMaxSize().background(containerColor)) {
        // Calm header: "Threads" on left, subtle options + settings on right
        Row(
            Modifier
                .fillMaxWidth()
                .statusBarsPadding()
                .padding(start = 20.dp, end = 12.dp, top = 12.dp, bottom = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                "Threads",
                style = MaterialTheme.typography.titleLargeEmphasized,
                color = MaterialTheme.colorScheme.onSurface,
                modifier = Modifier.weight(1f),
            )
            Box {
                IconButton(onClick = { optionsOpen = true }, modifier = Modifier.size(36.dp)) {
                    ZIcon(ZIcons.More, "Thread options", Modifier.size(18.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                }
                ActionMenu(
                    optionsOpen,
                    { optionsOpen = false },
                    listOfNotNull(
                        onNewSpace?.let { MenuAction("New space…", ZIcons.Plus, onClick = it) },
                        MenuAction("New section…", ZIcons.Folder) { newSection = "" },
                        MenuAction("Collapse all", ZIcons.Collapse) {
                            val front = ws?.front ?: return@MenuAction
                            for (section in front.sections) if (!section.collapsed) model.setSectionCollapsed(section.id, true)
                            val local = listOf("pinned", "recent") +
                                if (groupByProject) projectGroups(front.recent, ws.projects).map { it.id } else emptyList()
                            local.forEach { model.setGroupCollapsed(it, true) }
                        },
                        MenuAction("Group by project", ZIcons.Project, checked = groupByProject) { model.setGroupByProject(!groupByProject) },
                        MenuAction("Archived", ZIcons.Archive, onClick = onArchived),
                    ),
                )
            }
            Spacer(Modifier.width(4.dp))
            Box(
                Modifier
                    .size(32.dp)
                    .clip(CircleShape)
                    .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                    .clickable(onClickLabel = "Settings", onClick = onSettings)
                    .semantics { contentDescription = "Settings, ${model.accountName}" },
                contentAlignment = Alignment.Center,
            ) {
                ZIcon(ZIcons.Settings, "Settings", Modifier.size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }

        Box(Modifier.weight(1f).fillMaxWidth()) {
            PullToRefreshBox(
                isRefreshing = refreshing,
                onRefresh = {
                    refreshing = true
                    scope.launch {
                        model.refresh()
                        refreshing = false
                    }
                },
                state = pull,
                modifier = Modifier.fillMaxSize(),
                indicator = {
                    PullToRefreshDefaults.LoadingIndicator(
                        state = pull,
                        isRefreshing = refreshing,
                        modifier = Modifier.align(Alignment.TopCenter),
                    )
                },
            ) {
                LazyColumn(
                    state = list,
                    contentPadding = PaddingValues(top = 4.dp, bottom = 24.dp),
                    modifier = Modifier.fillMaxSize(),
                ) {
                    if (subtitle != null) {
                        item("status") {
                            val offline = connectivity?.state == ConnectivityState.OFFLINE
                            Row(
                                Modifier
                                    .padding(start = 20.dp, end = 16.dp, top = 2.dp, bottom = 6.dp)
                                    .then(if (offline) Modifier.clickable(onClickLabel = "Try again") { scope.launch { model.refresh() } } else Modifier),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                if (offline) {
                                    ZIcon(ZIcons.Offline, null, Modifier.size(14.dp), tint = MaterialTheme.colorScheme.error)
                                    Spacer(Modifier.width(6.dp))
                                }
                                Text(
                                    if (offline) "$subtitle · Tap to retry" else subtitle,
                                    style = MaterialTheme.typography.labelMedium,
                                    color = if (offline) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                    }

                    if (counts.second > 0 || filter != Filter.All) {
                        item("filters") {
                            Row(
                                Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()).padding(horizontal = 16.dp, vertical = 4.dp),
                                horizontalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                for (f in Filter.entries) {
                                    Pill(
                                        f.label,
                                        filter == f,
                                        onClick = { filter = f },
                                        count = when (f) {
                                            Filter.NeedsYou -> counts.second
                                            Filter.Working -> counts.first
                                            else -> null
                                        },
                                    )
                                }
                            }
                        }
                    }

                    if (ws == null) return@LazyColumn
                    val front = ws.front
                    when (filter) {
                        Filter.All -> {
                            // 1. Spaces — always separated from Threads
                            calmSectionHeader(
                                id = "spaces",
                                title = "Spaces",
                                trailingAction = onNewSpace?.let { onAdd ->
                                    {
                                        IconButton(onClick = onAdd, modifier = Modifier.size(28.dp)) {
                                            ZIcon(ZIcons.Plus, "New space", Modifier.size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                                        }
                                    }
                                },
                            )
                            if (front.spaces.isEmpty() && onNewSpace != null) {
                                item("spaces-empty") {
                                    Row(
                                        Modifier
                                            .fillMaxWidth()
                                            .clickable(onClick = onNewSpace)
                                            .padding(horizontal = 20.dp, vertical = 10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        ZIcon(ZIcons.Plus, null, Modifier.size(15.dp), tint = MaterialTheme.colorScheme.outline)
                                        Spacer(Modifier.width(10.dp))
                                        Text("New space", style = MaterialTheme.typography.bodyMedium, color = MaterialTheme.colorScheme.outline)
                                    }
                                }
                            } else {
                                itemsIndexed(front.spaces, key = { _, r -> "space/${r.id}" }) { i, row ->
                                    Box(Modifier.animateItem().padding(horizontal = 10.dp)) {
                                        SwipeableSessionRow(row, i, front.spaces.size, actions)
                                    }
                                }
                            }

                            // 2. Pinned & custom sections (Threads only)
                            if (front.pinned.isNotEmpty()) {
                                group(
                                    "pinned", "Pinned", front.pinned, actions,
                                    collapsed = "pinned" in collapsedGroups,
                                    onToggle = { model.setGroupCollapsed("pinned", "pinned" !in collapsedGroups) },
                                    menu = listOf(MenuAction("Reorder…", ZIcons.Sort) { reorder = true }),
                                )
                            }
                            for (section in front.sections) {
                                group(
                                    section.id, section.name, section.sessions, actions,
                                    collapsed = section.collapsed,
                                    onToggle = { model.setSectionCollapsed(section.id, !section.collapsed) },
                                    menu = listOf(
                                        MenuAction("Rename section…", ZIcons.Rename) { renameSection = section },
                                        MenuAction("Delete section", ZIcons.Delete, destructive = true) { model.deleteSection(section.id) },
                                    ),
                                )
                            }

                            // 3. Threads
                            if (groupByProject) {
                                val groups = projectGroups(front.recent, ws.projects)
                                if (groups.isNotEmpty()) {
                                    calmSectionHeader(id = "threads-divider", title = "Threads")
                                }
                                for (g in groups) {
                                    group(
                                        g.id, g.name, g.sessions, actions,
                                        collapsed = g.id in collapsedGroups,
                                        onToggle = { model.setGroupCollapsed(g.id, g.id !in collapsedGroups) },
                                        hideProject = true,
                                        showRule = false,
                                    )
                                }
                            } else {
                                group(
                                    "recent", "Threads", front.recent, actions,
                                    collapsed = false,
                                    onToggle = null,
                                )
                            }

                            // 4. Archived
                            if (ws.archived.isNotEmpty()) {
                                calmSectionHeader(id = "archived-header", title = "Archived")
                                item("archived-row") {
                                    Row(
                                        Modifier
                                            .fillMaxWidth()
                                            .clickable(onClick = onArchived)
                                            .padding(horizontal = 20.dp, vertical = 10.dp),
                                        verticalAlignment = Alignment.CenterVertically,
                                    ) {
                                        ZIcon(ZIcons.Archive, null, Modifier.size(16.dp), tint = MaterialTheme.colorScheme.outline)
                                        Spacer(Modifier.width(12.dp))
                                        Text(
                                            if (ws.archived.size == 1) "1 archived" else "${ws.archived.size} archived",
                                            style = MaterialTheme.typography.bodyMedium,
                                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        )
                                    }
                                }
                            }
                        }
                        Filter.NeedsYou -> group("f", null, frontRows(ws).filter { it.indicator == ThreadIndicator.AWAITING_INPUT }, actions)
                        Filter.Working -> group("f", null, frontRows(ws).filter { it.indicator == ThreadIndicator.WORKING || it.indicator == ThreadIndicator.WAITING }, actions)
                        Filter.Pinned -> group("f", null, front.pinned, actions)
                    }
                    val empty = when (filter) {
                        Filter.All -> front.spaces.isEmpty() && front.pinned.isEmpty() && front.sections.isEmpty() && front.recent.isEmpty()
                        Filter.NeedsYou -> counts.second == 0
                        Filter.Working -> counts.first == 0
                        Filter.Pinned -> front.pinned.isEmpty()
                    }
                    if (empty) item("empty") { EmptyState(filter) }
                }
            }
        }

        // Calm bottom drawer bar: Search, Voice, New thread
        Row(
            Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .padding(horizontal = 16.dp, vertical = 10.dp),
            horizontalArrangement = Arrangement.End,
            verticalAlignment = Alignment.CenterVertically,
        ) {
            TonalCircleButton(
                ZIcons.Search,
                "Search threads and spaces",
                onClick = onSearch,
                size = 42.dp,
                container = MaterialTheme.colorScheme.surfaceContainerHigh,
            )
            Spacer(Modifier.width(8.dp))
            searchActions()
            if (onNew != null) {
                Spacer(Modifier.width(8.dp))
                Surface(
                    onClick = onNew,
                    shape = CircleShape,
                    color = MaterialTheme.colorScheme.onSurface,
                    contentColor = MaterialTheme.colorScheme.background,
                    modifier = Modifier.size(42.dp).semantics { contentDescription = "New thread" },
                ) {
                    Box(contentAlignment = Alignment.Center) {
                        ZIcon(ZIcons.NewSession, null, Modifier.size(19.dp))
                    }
                }
            }
        }
    }

    newSection?.let { threadId ->
        TextPromptDialog("New section", "", "Create", ZIcons.Folder, onDismiss = { newSection = null }) { name ->
            val id = model.createSection(name)
            if (id != null && threadId.isNotEmpty()) model.move(threadId, id)
        }
    }
    renameSection?.let { section ->
        TextPromptDialog("Rename section", section.name, "Rename", ZIcons.Rename, onDismiss = { renameSection = null }) { name ->
            model.renameSection(section.id, name)
        }
    }
    if (reorder && ws != null) ReorderPinsSheet(model, ws.front.pinned) { reorder = false }
}

private fun LazyListScope.calmSectionHeader(
    id: String,
    title: String,
    count: Int? = null,
    showRule: Boolean = true,
    onClick: (() -> Unit)? = null,
    onLongClick: (() -> Unit)? = null,
    trailingAction: (@Composable () -> Unit)? = null,
) {
    item("h-$id") {
        Row(
            Modifier
                .fillMaxWidth()
                .then(
                    if (onClick != null || onLongClick != null) {
                        Modifier.combinedClickable(onClick = { onClick?.invoke() }, onLongClick = onLongClick)
                    } else {
                        Modifier
                    },
                )
                .padding(start = 20.dp, end = 14.dp, top = 16.dp, bottom = 6.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                title,
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
            if (count != null && count > 0) {
                Spacer(Modifier.width(6.dp))
                Text("$count", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.outline)
            }
            if (showRule) {
                HorizontalDivider(
                    modifier = Modifier.weight(1f).padding(horizontal = 10.dp),
                    color = MaterialTheme.colorScheme.outlineVariant,
                )
            } else {
                Spacer(Modifier.weight(1f))
            }
            trailingAction?.invoke()
        }
    }
}

class RowActions(
    val model: AppModel,
    val onOpen: (String) -> Unit,
    val archive: (SessionRow) -> Unit,
    val sections: List<Pair<String, String>>,
    val newSection: (String?) -> Unit,
    val selected: String? = null,
)

private fun LazyListScope.group(
    id: String,
    title: String?,
    rows: List<SessionRow>,
    actions: RowActions,
    collapsed: Boolean = false,
    onToggle: (() -> Unit)? = null,
    menu: List<MenuAction> = emptyList(),
    hideProject: Boolean = false,
    showRule: Boolean = true,
) {
    if (title != null) {
        item("h-$id") {
            var open by remember { mutableStateOf(false) }
            Box(Modifier.animateItem()) {
                Row(
                    Modifier
                        .fillMaxWidth()
                        .then(
                            if (onToggle != null || menu.isNotEmpty()) {
                                Modifier.combinedClickable(
                                    onClick = { onToggle?.invoke() },
                                    onLongClick = if (menu.isNotEmpty()) ({ open = true }) else null,
                                )
                            } else {
                                Modifier
                            },
                        )
                        .padding(start = 20.dp, end = 14.dp, top = 16.dp, bottom = 6.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(
                        title,
                        style = MaterialTheme.typography.labelLarge,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (onToggle != null && rows.isNotEmpty()) {
                        Spacer(Modifier.width(6.dp))
                        Text("${rows.size}", style = MaterialTheme.typography.labelMedium, color = MaterialTheme.colorScheme.outline)
                    }
                    if (showRule) {
                        HorizontalDivider(
                            modifier = Modifier.weight(1f).padding(horizontal = 10.dp),
                            color = MaterialTheme.colorScheme.outlineVariant,
                        )
                    } else {
                        Spacer(Modifier.weight(1f))
                    }
                    if (menu.isNotEmpty()) {
                        IconButton(onClick = { open = true }, modifier = Modifier.size(26.dp)) {
                            ZIcon(ZIcons.More, "$title options", Modifier.size(16.dp), tint = MaterialTheme.colorScheme.outline)
                        }
                    }
                    if (onToggle != null) {
                        IconButton(onClick = onToggle, modifier = Modifier.size(26.dp)) {
                            ZIcon(
                                if (collapsed) ZIcons.ChevronDown else ZIcons.ChevronUp,
                                if (collapsed) "Expand" else "Collapse",
                                Modifier.size(15.dp),
                                tint = MaterialTheme.colorScheme.outline,
                            )
                        }
                    }
                }
                Box(Modifier.align(Alignment.TopEnd).padding(end = 12.dp, top = 16.dp)) { ActionMenu(open, { open = false }, menu) }
            }
        }
    } else {
        item("h-$id") { Spacer(Modifier.height(6.dp)) }
    }
    if (collapsed) return
    itemsIndexed(rows, key = { _, r -> "$id/${r.id}" }) { i, row ->
        Box(Modifier.animateItem().padding(horizontal = 10.dp)) {
            SwipeableSessionRow(row, i, rows.size, actions, hideProject = hideProject)
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
private fun SwipeableSessionRow(row: SessionRow, index: Int, count: Int, actions: RowActions, hideProject: Boolean = false) {
    val state = rememberSwipeToDismissBoxState()
    val scope = rememberCoroutineScope()
    val shape = RoundedCornerShape(12.dp)
    SwipeToDismissBox(
        state = state,
        enableDismissFromStartToEnd = !row.isSpace,
        onDismiss = {
            when (it) {
                SwipeToDismissBoxValue.EndToStart -> actions.archive(row)
                SwipeToDismissBoxValue.StartToEnd -> {
                    actions.model.setPinned(row.id, !row.pinned)
                    scope.launch { state.reset() }
                }
                else -> Unit
            }
        },
        backgroundContent = {
            val pinning = state.dismissDirection == SwipeToDismissBoxValue.StartToEnd
            Surface(
                Modifier.fillMaxSize(),
                shape = shape,
                color = if (pinning) MaterialTheme.colorScheme.secondaryContainer else MaterialTheme.colorScheme.tertiaryContainer,
            ) {
                Box(
                    Modifier.padding(horizontal = 24.dp),
                    contentAlignment = if (pinning) Alignment.CenterStart else Alignment.CenterEnd,
                ) {
                    if (pinning) {
                        ZIcon(ZIcons.Pin, if (row.pinned) "Unpin" else "Pin", tint = MaterialTheme.colorScheme.onSecondaryContainer)
                    } else {
                        ZIcon(ZIcons.Archive, "Archive", tint = MaterialTheme.colorScheme.onTertiaryContainer)
                    }
                }
            }
        },
    ) {
        SessionItem(row, index, count, actions, hideProject = hideProject)
    }
}

@Composable
fun cardColor() = if (LocalDarkTheme.current) MaterialTheme.colorScheme.surfaceContainer else MaterialTheme.colorScheme.surfaceContainerLowest

@OptIn(ExperimentalMaterial3ExpressiveApi::class)
@Composable
fun SessionItem(row: SessionRow, index: Int, count: Int, actions: RowActions, hideProject: Boolean = false) {
    var menu by remember { mutableStateOf(false) }
    var moving by remember { mutableStateOf(false) }
    var renaming by remember { mutableStateOf(false) }
    val haptics = LocalHapticFeedback.current
    val model = actions.model
    val selected = row.id == actions.selected
    Box {
        Surface(
            shape = RoundedCornerShape(12.dp),
            color = if (selected) MaterialTheme.colorScheme.surfaceContainerHigh else Color.Transparent,
            modifier = Modifier
                .fillMaxWidth()
                .clip(RoundedCornerShape(12.dp))
                .combinedClickable(
                    onClick = { actions.onOpen(row.id) },
                    onLongClick = {
                        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
                        menu = true
                    },
                ),
        ) {
            Row(
                Modifier.padding(horizontal = 10.dp, vertical = 9.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.size(22.dp), contentAlignment = Alignment.Center) {
                    if (row.isSpace) {
                        SpaceMark(
                            size = 18.dp,
                            tint = if (row.indicator == ThreadIndicator.AWAITING_INPUT || row.indicator == ThreadIndicator.WORKING) {
                                MaterialTheme.colorScheme.primary
                            } else {
                                MaterialTheme.colorScheme.onSurfaceVariant
                            },
                        )
                    } else {
                        HarnessMark(
                            row.harness,
                            17.dp,
                            tint = MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.8f),
                        )
                    }
                }
                Spacer(Modifier.width(12.dp))
                Column(Modifier.weight(1f)) {
                    Text(
                        row.title,
                        style = if (row.unseen) MaterialTheme.typography.titleMediumEmphasized else MaterialTheme.typography.titleMedium,
                        color = if (row.unseen) MaterialTheme.colorScheme.onSurface else MaterialTheme.colorScheme.onSurface.copy(alpha = 0.9f),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Spacer(Modifier.height(2.dp))
                    Subline(row, hideProject = hideProject)
                }
                Spacer(Modifier.width(10.dp))
                Column(horizontalAlignment = Alignment.End, verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    StatusLabel(row)
                    if (!row.isSpace) {
                        row.pullRequest?.let { PrBadge(it.number, it.state) }
                    }
                }
            }
        }
        ActionMenu(
            menu,
            { menu = false },
            if (row.isSpace) {
                listOf(
                    MenuAction("Rename…", ZIcons.Rename) { renaming = true },
                    MenuAction("Archive", ZIcons.Archive, destructive = true) { actions.archive(row) },
                )
            } else {
                listOf(
                    MenuAction(if (row.pinned) "Unpin" else "Pin", ZIcons.Pin) { model.setPinned(row.id, !row.pinned) },
                    MenuAction("Move to section…", ZIcons.Folder) { moving = true },
                    MenuAction("Rename…", ZIcons.Rename) { renaming = true },
                    MenuAction("Archive", ZIcons.Archive, destructive = true) { actions.archive(row) },
                )
            },
        )
        ChoiceMenu(
            moving,
            { moving = false },
            listOf(
                MenuSection("Move to section", actions.sections.map { (id, name) ->
                    MenuChoice(name, row.sectionId == id, leading = { ZIcon(ZIcons.Folder, null, Modifier.size(20.dp)) }) { model.move(row.id, id) }
                } + listOf(
                    MenuChoice("No section", row.sectionId == null, leading = { ZIcon(ZIcons.Home, null, Modifier.size(20.dp)) }) { model.move(row.id, null) },
                    MenuChoice("New section…", false, leading = { ZIcon(ZIcons.Plus, null, Modifier.size(20.dp)) }) { actions.newSection(row.id) },
                )),
            ),
        )
    }
    if (renaming) RenameDialog(row.title, isSpace = row.isSpace, onDismiss = { renaming = false }) { model.rename(row.id, it) }
}

@Composable
fun HarnessTile(row: SessionRow) {
    Box(Modifier.size(32.dp), contentAlignment = Alignment.Center) {
        if (row.isSpace) {
            SpaceMark(18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        } else {
            HarnessMark(row.harness, 18.dp, tint = MaterialTheme.colorScheme.onSurfaceVariant)
        }
    }
}

internal fun waitingLine(row: SessionRow): String? = waitingParts(row)?.let { (first, more) -> first + more }

internal fun waitingParts(row: SessionRow): Pair<String, String>? {
    val first = row.waitingOn.firstOrNull() ?: return null
    val more = row.waitingOn.size - 1
    return "Waiting on $first" to if (more > 0) " (+$more more)" else ""
}

@Composable
private fun Subline(row: SessionRow, hideProject: Boolean = false) {
    val muted = MaterialTheme.colorScheme.outline
    val secondary = MaterialTheme.colorScheme.onSurfaceVariant
    if (row.isSpace) {
        val parts = buildList {
            row.project?.name?.let { add(it) }
            val n = row.spaceThreadCount.toInt()
            if (n > 0) add(if (n == 1) "1 thread" else "$n threads")
        }
        val text = if (parts.isNotEmpty()) parts.joinToString(" · ") else row.goal?.takeIf { it.isNotBlank() } ?: row.preview ?: "Space"
        Text(text, style = MaterialTheme.typography.bodySmall, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
        return
    }
    val waiting = waitingParts(row)
    if (waiting != null) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text(waiting.first, style = MaterialTheme.typography.bodySmall, color = secondary, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f, fill = false))
            if (waiting.second.isNotEmpty()) Text(waiting.second, style = MaterialTheme.typography.bodySmall, color = muted, maxLines = 1, softWrap = false)
        }
        return
    }
    val text = if (hideProject) {
        row.preview?.takeIf { it.isNotBlank() } ?: row.branch?.takeIf { it.isNotBlank() } ?: ""
    } else {
        val proj = row.project?.name
        val detail = row.preview?.takeIf { it.isNotBlank() } ?: row.branch?.takeIf { it.isNotBlank() }
        when {
            proj != null && detail != null -> "$proj · $detail"
            proj != null -> proj
            detail != null -> detail
            else -> row.deviceName ?: "No project"
        }
    }
    if (text.isNotEmpty()) {
        Text(text, style = MaterialTheme.typography.bodySmall, color = muted, maxLines = 1, overflow = TextOverflow.Ellipsis)
    }
}

@Composable
fun PrBadge(number: ULong, state: PullRequestState) {
    val tone = when (state) {
        PullRequestState.OPEN -> successColor()
        PullRequestState.MERGED -> MaterialTheme.colorScheme.primary
        PullRequestState.CLOSED -> MaterialTheme.colorScheme.error
    }
    Surface(shape = RoundedCornerShape(6.dp), color = tone.copy(alpha = 0.10f), contentColor = tone) {
        Row(Modifier.padding(horizontal = 5.dp, vertical = 1.dp), verticalAlignment = Alignment.CenterVertically) {
            ZIcon(ZIcons.PullRequest, null, Modifier.size(11.dp))
            Spacer(Modifier.width(3.dp))
            Text("$number", style = MaterialTheme.typography.labelSmall)
        }
    }
}

@Composable
fun RenameDialog(current: String, isSpace: Boolean = false, onDismiss: () -> Unit, onRename: (String) -> Unit) =
    TextPromptDialog(if (isSpace) "Rename space" else "Rename thread", current, "Rename", ZIcons.Rename, onDismiss, onRename)

@Composable
fun NewSpaceDialog(model: AppModel, onDismiss: () -> Unit, onCreated: (String) -> Unit) {
    val workspace by model.workspace.collectAsState()
    androidx.compose.runtime.LaunchedEffect(Unit) { if (model.cloud.info == null) model.cloud.refresh() }
    val projects = workspace?.projects.orEmpty().filter { !it.isCloud || model.cloudOffered }
    val scope = rememberCoroutineScope()
    var creating by remember { mutableStateOf(false) }
    val cloud = model.cloud.info?.deviceId?.takeIf { model.cloudOffered }
    val hosts = remember(workspace) { workspace?.devices.orEmpty().filter { it.isExecutionHost } }
    var name by remember { mutableStateOf("") }
    var goal by remember { mutableStateOf("") }
    val defaultDraft = model.lastDraft
    var projectId by remember(projects) {
        mutableStateOf(
            defaultDraft.projectId?.takeIf { id -> projects.any { it.id == id } }
                ?: (projects.firstOrNull { it.deviceOnline } ?: projects.firstOrNull())?.id,
        )
    }
    var hostId by remember { mutableStateOf((hosts.firstOrNull { it.online } ?: hosts.firstOrNull())?.id) }
    var pickingProject by remember { mutableStateOf(false) }
    val pickedProject = projects.firstOrNull { it.id == projectId }
    val useCloud = pickedProject?.isCloud ?: (cloud != null && hostId == cloud)
    val resetModel = useCloud && defaultDraft.harness !in sh.rikalabs.pacific.android.core.CloudStore.harnesses
    AlertDialog(
        onDismissRequest = onDismiss,
        icon = { SpaceMark(24.dp, tint = MaterialTheme.colorScheme.primary) },
        title = { Text("New space") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Name") },
                    placeholder = { Text("e.g. Mobile Polish") },
                    singleLine = true,
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                OutlinedTextField(
                    value = goal,
                    onValueChange = { goal = it },
                    label = { Text("Goal (optional)") },
                    placeholder = { Text("What should this space coordinate?") },
                    minLines = 2,
                    maxLines = 4,
                    shape = RoundedCornerShape(14.dp),
                    modifier = Modifier.fillMaxWidth(),
                )
                Box {
                    Surface(
                        onClick = { pickingProject = true },
                        shape = RoundedCornerShape(12.dp),
                        color = MaterialTheme.colorScheme.surfaceContainerHigh,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Row(Modifier.padding(horizontal = 12.dp, vertical = 10.dp), verticalAlignment = Alignment.CenterVertically) {
                            ZIcon(if (pickedProject != null) ZIcons.Project else ZIcons.Laptop, null, Modifier.size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                            Spacer(Modifier.width(8.dp))
                            Text(
                                pickedProject?.let { "${it.groupName} · ${it.deviceName ?: "Host"}" }
                                    ?: "Cloud".takeIf { cloud != null && hostId == cloud }
                                    ?: hosts.firstOrNull { it.id == hostId }?.name
                                    ?: "No computer available",
                                style = MaterialTheme.typography.bodyMedium,
                                modifier = Modifier.weight(1f),
                                maxLines = 1,
                                overflow = TextOverflow.Ellipsis,
                            )
                            ZIcon(ZIcons.ChevronDown, null, Modifier.size(16.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                        }
                    }
                    ChoiceMenu(
                        pickingProject,
                        { pickingProject = false },
                        listOf(
                            MenuSection(
                                "Project",
                                projects.map { p ->
                                    MenuChoice(p.groupName, p.id == projectId, p.deviceName) { projectId = p.id }
                                },
                            ),
                            MenuSection(
                                "No project",
                                hosts.map { host ->
                                    MenuChoice(host.name, projectId == null && hostId == host.id) {
                                        projectId = null
                                        hostId = host.id
                                    }
                                } + listOfNotNull(cloud?.let { device ->
                                    MenuChoice("Cloud", projectId == null && hostId == device) {
                                        projectId = null
                                        hostId = device
                                    }
                                }),
                            ),
                        ),
                    )
                }
                Text(
                    "A space speaks first when created, then stays quiet unless it chooses to reply.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            TextButton(
                onClick = {
                    creating = true
                    scope.launch {
                        val id = model.createSpace(
                            name = name.trim(),
                            goal = goal.trim().ifEmpty { null },
                            projectId = projectId,
                            hostId = hostId,
                            harness = if (resetModel) "claude-code" else defaultDraft.harness,
                            model = if (resetModel) null else defaultDraft.model,
                            effort = if (resetModel) null else defaultDraft.effort,
                        )
                        creating = false
                        if (id != null) onCreated(id)
                    }
                },
                enabled = !creating && name.isNotBlank() && (projectId != null || hostId != null),
            ) { Text("Create") }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

@Composable
fun TextPromptDialog(title: String, current: String, confirm: String, icon: Int, onDismiss: () -> Unit, onConfirm: (String) -> Unit) {
    var text by remember { mutableStateOf(current) }
    val focus = remember { androidx.compose.ui.focus.FocusRequester() }
    androidx.compose.runtime.LaunchedEffect(Unit) { focus.requestFocus() }
    AlertDialog(
        onDismissRequest = onDismiss,
        icon = { ZIcon(icon, null) },
        title = { Text(title) },
        text = {
            OutlinedTextField(
                text, { text = it },
                singleLine = true,
                shape = RoundedCornerShape(16.dp),
                modifier = Modifier.focusRequester(focus),
            )
        },
        confirmButton = {
            TextButton(onClick = { onConfirm(text.trim()); onDismiss() }, enabled = text.isNotBlank()) { Text(confirm) }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text("Cancel") } },
    )
}

@OptIn(ExperimentalMaterial3Api::class, ExperimentalMaterial3ExpressiveApi::class)
@Composable
private fun ReorderPinsSheet(model: AppModel, pinned: List<SessionRow>, onDismiss: () -> Unit) {
    val sheet = androidx.compose.material3.rememberModalBottomSheetState(skipPartiallyExpanded = true)
    androidx.compose.material3.ModalBottomSheet(onDismissRequest = onDismiss, sheetState = sheet, containerColor = MaterialTheme.colorScheme.surfaceContainerLow) {
        Text("Reorder pinned", style = MaterialTheme.typography.headlineSmallEmphasized, modifier = Modifier.padding(start = 24.dp, bottom = 16.dp))
        LazyColumn(contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 24.dp)) {
            itemsIndexed(pinned, key = { _, r -> r.id }) { i, row ->
                SegmentedListItem(
                    onClick = {},
                    shapes = segmentedShapes(i, pinned.size),
                    colors = ListItemDefaults.segmentedColors(containerColor = cardColor()),
                    leadingContent = { HarnessTile(row) },
                    trailingContent = {
                        Row {
                            IconButton(onClick = { model.movePin(row.id, pinned.getOrNull(i - 2)?.id, pinned[i - 1].id) }, enabled = i > 0) {
                                ZIcon(ZIcons.ChevronUp, "Move up", Modifier.size(20.dp))
                            }
                            IconButton(onClick = { model.movePin(row.id, pinned[i + 1].id, pinned.getOrNull(i + 2)?.id) }, enabled = i < pinned.size - 1) {
                                ZIcon(ZIcons.ChevronDown, "Move down", Modifier.size(20.dp))
                            }
                        }
                    },
                    modifier = Modifier.animateItem().padding(bottom = ListItemDefaults.SegmentedGap),
                ) { Text(row.title, style = MaterialTheme.typography.titleMedium, maxLines = 1, overflow = TextOverflow.Ellipsis) }
            }
        }
    }
}

@Composable
private fun EmptyState(filter: Filter) {
    Column(Modifier.fillMaxWidth().padding(48.dp), horizontalAlignment = Alignment.CenterHorizontally) {
        ZIcon(ZIcons.Thread, null, Modifier.size(36.dp), tint = MaterialTheme.colorScheme.outline)
        Spacer(Modifier.height(10.dp))
        Text(
            when (filter) {
                Filter.All -> "No threads yet"
                Filter.NeedsYou -> "Nothing needs you"
                Filter.Working -> "No agents working"
                Filter.Pinned -> "Nothing pinned"
            },
            style = MaterialTheme.typography.titleMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
    }
}
