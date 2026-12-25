package sh.rikalabs.pacific.android.ui

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.ListItemDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.unit.dp
import sh.rikalabs.pacific.android.core.AppModel
import sh.rikalabs.pacific.android.design.ZIcon
import sh.rikalabs.pacific.android.design.ZIcons

@Composable
fun SearchScreen(model: AppModel, onBack: () -> Unit, onOpen: (String) -> Unit) {
    val client by model.client.collectAsState()
    val workspace by model.workspace.collectAsState()
    var query by remember { mutableStateOf("") }
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    var newSection by remember { mutableStateOf<String?>(null) }
    val actions = RowActions(
        model = model,
        onOpen = onOpen,
        archive = { model.archive(it.id) },
        sections = workspace?.front?.sections.orEmpty().map { it.id to it.name },
        newSection = { newSection = it },
    )
    val results = remember(query, workspace) {
        val q = query.trim()
        if (q.isEmpty()) {
            workspace?.front?.let { it.spaces + it.recent }.orEmpty()
        } else {
            client?.search(q, 60u)?.map { it.session }.orEmpty()
        }
    }
    val spaceResults = remember(results) { results.filter { it.isSpace } }
    val threadResults = remember(results) { results.filter { !it.isSpace } }
    LazyColumn(
        Modifier.fillMaxSize().imePadding(),
        contentPadding = PaddingValues(bottom = 32.dp),
        verticalArrangement = Arrangement.spacedBy(ListItemDefaults.SegmentedGap),
    ) {
        item {
            Row(Modifier.statusBarsPadding().padding(12.dp), verticalAlignment = Alignment.CenterVertically) {
                TonalCircleButton(ZIcons.Back, "Back", onClick = onBack)
                Spacer(Modifier.width(10.dp))
                Surface(shape = RoundedCornerShape(50), color = MaterialTheme.colorScheme.surfaceContainerHigh, modifier = Modifier.weight(1f)) {
                    Row(Modifier.heightIn(min = 56.dp).padding(horizontal = 20.dp), verticalAlignment = Alignment.CenterVertically) {
                        ZIcon(ZIcons.Search, null, Modifier.size(20.dp), tint = MaterialTheme.colorScheme.onSurfaceVariant)
                        Spacer(Modifier.width(12.dp))
                        Box(Modifier.weight(1f)) {
                            if (query.isEmpty()) Text("Threads, spaces, projects", color = MaterialTheme.colorScheme.onSurfaceVariant, style = MaterialTheme.typography.bodyLarge)
                            BasicTextField(
                                query,
                                { query = it },
                                singleLine = true,
                                textStyle = MaterialTheme.typography.bodyLarge.copy(color = MaterialTheme.colorScheme.onSurface),
                                cursorBrush = SolidColor(MaterialTheme.colorScheme.primary),
                                modifier = Modifier.fillMaxWidth().focusRequester(focus),
                            )
                        }
                    }
                }
            }
        }
        if (spaceResults.isNotEmpty()) {
            item("h-spaces") {
                Text(
                    "Spaces",
                    style = MaterialTheme.typography.titleSmallEmphasized,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(start = 24.dp, top = 8.dp, bottom = 4.dp),
                )
            }
            itemsIndexed(spaceResults, key = { _, r -> "sp/${r.id}" }) { i, row ->
                Box(Modifier.padding(horizontal = 12.dp)) {
                    SessionItem(row, i, spaceResults.size, actions)
                }
            }
        }
        if (threadResults.isNotEmpty()) {
            item("h-threads") {
                Text(
                    if (query.isBlank()) "Threads" else "Threads (${threadResults.size})",
                    style = MaterialTheme.typography.titleSmallEmphasized,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier.padding(start = 24.dp, top = 12.dp, bottom = 4.dp),
                )
            }
            itemsIndexed(threadResults, key = { _, r -> "th/${r.id}" }) { i, row ->
                Box(Modifier.padding(horizontal = 12.dp)) {
                    SessionItem(row, i, threadResults.size, actions)
                }
            }
        }
    }
    newSection?.let { threadId ->
        TextPromptDialog("New section", "", "Create", ZIcons.Folder, onDismiss = { newSection = null }) { name ->
            model.createSection(name)?.let { id -> model.move(threadId, id) }
        }
    }
}
