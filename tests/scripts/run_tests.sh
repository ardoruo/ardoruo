#!/bin/bash

# ArdorUO 測試運行腳本
# 用法: ./scripts/run_tests.sh [選項]
# 選項:
#   --unit      只運行單元測試
#   --integration 只運行集成測試
#   --performance 只運行性能測試
#   --all       運行所有測試（默認）
#   --help      顯示幫助信息

set -e

# 顏色定義
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m' # No Color

# 函數定義
print_header() {
    echo -e "${BLUE}========================================${NC}"
    echo -e "${BLUE}  $1${NC}"
    echo -e "${BLUE}========================================${NC}"
}

print_success() {
    echo -e "${GREEN}✅ $1${NC}"
}

print_error() {
    echo -e "${RED}❌ $1${NC}"
}

print_warning() {
    echo -e "${YELLOW}⚠️  $1${NC}"
}

print_info() {
    echo -e "${BLUE}ℹ️  $1${NC}"
}

# 檢查 cargo 是否可用
check_cargo() {
    if ! command -v cargo &> /dev/null; then
        print_error "Cargo 未安裝或不在 PATH 中"
        exit 1
    fi
}

# 運行單元測試
run_unit_tests() {
    print_header "運行單元測試"
    
    local test_categories=("crypto" "network" "ecs" "script" "resources")
    local total_passed=0
    local total_failed=0
    
    for category in "${test_categories[@]}"; do
        print_info "測試類別: $category"
        
        # 查找該類別下的測試文件
        local test_files=$(find "tests/unit/$category" -name "*.rs" 2>/dev/null || true)
        
        if [ -z "$test_files" ]; then
            print_warning "未找到 $category 類別的測試文件"
            continue
        fi
        
        for test_file in $test_files; do
            local test_name=$(basename "$test_file" .rs)
            print_info "  運行測試: $test_name"
            
            if cargo test --test "$test_name" -- --nocapture 2>&1 | grep -q "test result: ok"; then
                print_success "  $test_name: 通過"
                ((total_passed++))
            else
                print_error "  $test_name: 失敗"
                ((total_failed++))
            fi
        done
    done
    
    echo -e "\n${BLUE}單元測試結果:${NC}"
    echo -e "  ${GREEN}通過: $total_passed${NC}"
    echo -e "  ${RED}失敗: $total_failed${NC}"
    
    if [ $total_failed -gt 0 ]; then
        return 1
    fi
    return 0
}

# 運行集成測試
run_integration_tests() {
    print_header "運行集成測試"
    
    local test_categories=("login" "game_logic" "persistence")
    local total_passed=0
    local total_failed=0
    
    for category in "${test_categories[@]}"; do
        print_info "測試類別: $category"
        
        # 查找該類別下的測試文件
        local test_files=$(find "tests/integration/$category" -name "*.rs" 2>/dev/null || true)
        
        if [ -z "$test_files" ]; then
            print_warning "未找到 $category 類別的測試文件"
            continue
        fi
        
        for test_file in $test_files; do
            local test_name=$(basename "$test_file" .rs)
            print_info "  運行測試: $test_name"
            
            if cargo test --test "$test_name" -- --nocapture 2>&1 | grep -q "test result: ok"; then
                print_success "  $test_name: 通過"
                ((total_passed++))
            else
                print_error "  $test_name: 失敗"
                ((total_failed++))
            fi
        done
    done
    
    # 運行根目錄的集成測試
    print_info "測試類別: 根目錄集成測試"
    local root_tests=$(find "tests/integration" -maxdepth 1 -name "*.rs" 2>/dev/null || true)
    
    for test_file in $root_tests; do
        local test_name=$(basename "$test_file" .rs)
        print_info "  運行測試: $test_name"
        
        if cargo test --test "$test_name" -- --nocapture 2>&1 | grep -q "test result: ok"; then
            print_success "  $test_name: 通過"
            ((total_passed++))
        else
            print_error "  $test_name: 失敗"
            ((total_failed++))
        fi
    done
    
    echo -e "\n${BLUE}集成測試結果:${NC}"
    echo -e "  ${GREEN}通過: $total_passed${NC}"
    echo -e "  ${RED}失敗: $total_failed${NC}"
    
    if [ $total_failed -gt 0 ]; then
        return 1
    fi
    return 0
}

# 運行性能測試
run_performance_tests() {
    print_header "運行性能測試"
    
    local test_files=$(find "tests/performance" -name "*.rs" 2>/dev/null || true)
    local total_passed=0
    local total_failed=0
    
    if [ -z "$test_files" ]; then
        print_warning "未找到性能測試文件"
        return 0
    fi
    
    for test_file in $test_files; do
        local test_name=$(basename "$test_file" .rs)
        print_info "運行測試: $test_name"
        
        # 性能測試使用 release 模式
        if cargo test --release --test "$test_name" -- --nocapture 2>&1 | grep -q "test result: ok"; then
            print_success "  $test_name: 通過"
            ((total_passed++))
        else
            print_error "  $test_name: 失敗"
            ((total_failed++))
        fi
    done
    
    echo -e "\n${BLUE}性能測試結果:${NC}"
    echo -e "  ${GREEN}通過: $total_passed${NC}"
    echo -e "  ${RED}失敗: $total_failed${NC}"
    
    if [ $total_failed -gt 0 ]; then
        return 1
    fi
    return 0
}

# 運行所有測試
run_all_tests() {
    print_header "運行所有測試"
    
    local unit_result=0
    local integration_result=0
    local performance_result=0
    
    run_unit_tests || unit_result=1
    echo ""
    
    run_integration_tests || integration_result=1
    echo ""
    
    run_performance_tests || performance_result=1
    echo ""
    
    print_header "測試總結"
    
    if [ $unit_result -eq 0 ]; then
        print_success "單元測試: 全部通過"
    else
        print_error "單元測試: 有失敗"
    fi
    
    if [ $integration_result -eq 0 ]; then
        print_success "集成測試: 全部通過"
    else
        print_error "集成測試: 有失敗"
    fi
    
    if [ $performance_result -eq 0 ]; then
        print_success "性能測試: 全部通過"
    else
        print_error "性能測試: 有失敗"
    fi
    
    local total_result=$((unit_result + integration_result + performance_result))
    
    if [ $total_result -eq 0 ]; then
        print_success "\n🎉 所有測試通過！"
        return 0
    else
        print_error "\n💥 有測試失敗！"
        return 1
    fi
}

# 顯示幫助信息
show_help() {
    echo "ArdorUO 測試運行腳本"
    echo ""
    echo "用法: $0 [選項]"
    echo ""
    echo "選項:"
    echo "  --unit        只運行單元測試"
    echo "  --integration 只運行集成測試"
    echo "  --performance 只運行性能測試"
    echo "  --all         運行所有測試（默認）"
    echo "  --help        顯示幫助信息"
    echo ""
    echo "示例:"
    echo "  $0 --unit        # 只運行單元測試"
    echo "  $0 --all         # 運行所有測試"
    echo "  $0               # 運行所有測試（默認）"
}

# 主函數
main() {
    check_cargo
    
    local mode="all"
    
    # 解析命令行參數
    while [[ $# -gt 0 ]]; do
        case $1 in
            --unit)
                mode="unit"
                shift
                ;;
            --integration)
                mode="integration"
                shift
                ;;
            --performance)
                mode="performance"
                shift
                ;;
            --all)
                mode="all"
                shift
                ;;
            --help|-h)
                show_help
                exit 0
                ;;
            *)
                print_error "未知選項: $1"
                show_help
                exit 1
                ;;
        esac
    done
    
    # 根據模式運行測試
    case $mode in
        unit)
            run_unit_tests
            ;;
        integration)
            run_integration_tests
            ;;
        performance)
            run_performance_tests
            ;;
        all)
            run_all_tests
            ;;
    esac
    
    local exit_code=$?
    echo -e "\n${BLUE}測試完成，退出碼: $exit_code${NC}"
    exit $exit_code
}

# 運行主函數
main "$@"