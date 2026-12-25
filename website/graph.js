// The playable repository in the hero: a pure model, so that it can be tested without a page.
// Every operation returns a new state; undo simply goes back to an earlier one, like the snapshots in the app.

const MESSAGES = [
  "显示湿度",
  "修正小数位",
  "低温时提醒",
  "读数写入日志",
  "补充接线说明",
  "支持负温度",
  "整理图表颜色",
  "缩短启动时间",
];

const SIDE_BRANCHES = [
  { name: "feature", lane: 1 },
  { name: "fix", lane: 2 },
];

function lastColumn(state) {
  return Math.max(...state.commits.map((commit) => commit.column));
}

function commitById(state, id) {
  return state.commits.find((commit) => commit.id === id);
}

function append(state, lane, parents, message) {
  const id = state.nextId;
  return {
    id,
    state: {
      ...state,
      nextId: id + 1,
      commits: [...state.commits, { id, lane, parents, message, column: lastColumn(state) + 1 }],
    },
  };
}

export function initialState() {
  return {
    nextId: 8,
    head: "feature",
    commits: [
      { id: 1, lane: 0, parents: [], message: "新建项目", column: 0 },
      { id: 2, lane: 0, parents: [1], message: "读取温度", column: 1 },
      { id: 3, lane: 1, parents: [2], message: "画出图表", column: 2 },
      { id: 4, lane: 0, parents: [2], message: "写使用说明", column: 3 },
      { id: 5, lane: 0, parents: [4, 3], message: "合并 charts", column: 4 },
      { id: 6, lane: 1, parents: [5], message: "加上网页", column: 5 },
      { id: 7, lane: 1, parents: [6], message: "调整布局", column: 6 },
    ],
    branches: [
      { name: "main", lane: 0, commit: 5 },
      { name: "feature", lane: 1, commit: 7 },
    ],
  };
}

export function headBranch(state) {
  return state.branches.find((branch) => branch.name === state.head);
}

/** The side branch a merge would bring into main, or undefined when there is nothing to merge. */
export function mergeSource(state) {
  const main = state.branches.find((branch) => branch.name === "main");
  const ready = state.branches.filter((branch) => {
    return branch.name !== "main" && branch.commit !== main.commit && commitById(state, branch.commit).lane === branch.lane;
  });
  return ready.find((branch) => branch.name === state.head) ?? ready.at(-1);
}

export function canRun(state, action) {
  switch (action) {
    case "commit":
      return true;
    case "branch":
      return state.branches.length <= SIDE_BRANCHES.length;
    case "merge":
      return mergeSource(state) !== undefined;
    case "wreck":
      return state.commits.length > 1;
    default:
      return false;
  }
}

/** Runs one action and returns `{ state, title, detail }`, or null when it does not apply. */
export function run(state, action) {
  if (!canRun(state, action)) {
    return null;
  }
  if (action === "commit") {
    const branch = headBranch(state);
    const message = MESSAGES[state.nextId % MESSAGES.length];
    const added = append(state, branch.lane, [branch.commit], message);
    const branches = state.branches.map((item) => {
      return item.name === branch.name ? { ...item, commit: added.id } : item;
    });
    return { state: { ...added.state, branches }, title: "提交", detail: message };
  }
  if (action === "branch") {
    const free = SIDE_BRANCHES.find((side) => {
      return !state.branches.some((branch) => branch.name === side.name);
    });
    const branches = [...state.branches, { ...free, commit: headBranch(state).commit }];
    return { state: { ...state, branches, head: free.name }, title: "新建分支", detail: free.name };
  }
  if (action === "merge") {
    const source = mergeSource(state);
    const main = state.branches.find((branch) => branch.name === "main");
    const added = append(state, 0, [main.commit, source.commit], `合并 ${source.name}`);
    const branches = state.branches
      .filter((branch) => branch.name !== source.name)
      .map((branch) => {
        return branch.name === "main" ? { ...branch, commit: added.id } : branch;
      });
    return { state: { ...added.state, branches, head: "main" }, title: "合并", detail: `${source.name} 到 main` };
  }
  const root = state.commits[0];
  return {
    state: { ...state, commits: [root], branches: [{ name: "main", lane: 0, commit: root.id }], head: "main" },
    wreck: true,
    title: "重置并删掉分支",
    detail: `丢掉 ${state.commits.length - 1} 个提交`,
  };
}

/** Moves HEAD to another branch. Null when it is already there or the branch does not exist. */
export function switchTo(state, name) {
  if (name === state.head || !state.branches.some((branch) => branch.name === name)) {
    return null;
  }
  return { state: { ...state, head: name }, title: "切换分支", detail: name };
}

/** The operation log. `done` steps are in effect, the ones after them can be redone. */
export class Journal {
  constructor(state) {
    this.start = state;
    this.steps = [];
    this.done = 0;
  }

  get state() {
    return this.done === 0 ? this.start : this.steps[this.done - 1].state;
  }

  get canUndo() {
    return this.done > 0;
  }

  get canRedo() {
    return this.done < this.steps.length;
  }

  record(step) {
    if (step === null) {
      return false;
    }
    this.steps = [...this.steps.slice(0, this.done), step];
    this.done += 1;
    return true;
  }

  undo() {
    if (!this.canUndo) {
      return false;
    }
    this.done -= 1;
    return true;
  }

  redo() {
    if (!this.canRedo) {
      return false;
    }
    this.done += 1;
    return true;
  }

  /** Goes to the state after the first `count` steps. The later ones stay and can be redone. */
  goTo(count) {
    if (!Number.isInteger(count) || count < 0 || count > this.steps.length || count === this.done) {
      return false;
    }
    this.done = count;
    return true;
  }
}
